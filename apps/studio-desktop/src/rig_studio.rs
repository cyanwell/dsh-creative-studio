//! 灵动工坊（SoulRig Studio）—— Creative Studio v4 第 11 工作台。
//!
//! 职责：
//! - 纯 Rust 60fps OpenGL 实时舞台（基于 `studio_rig::gl_renderer::SoulRigGlRenderer` + `eframe::egui_glow::CallbackFn`），
//!   无 GL 上下文或初始化失败时优雅回退至 `CpuRasterizer` 软光栅纹理预览；
//! - 三栏专业工作台布局：左栏图层语义/遮罩与热加载插件平台、中栏 60fps 互动舞台与砚青原声语音口型联调、
//!   右栏快捷表情/标准 Cubism 参数滑块/物理微调与一键工业导出；
//! - 所有后端 HTTP（`/api/v1/rigs/*`、`/api/v1/rig-plugins/*`）与本机 TTS（`127.0.0.1:8899`）请求均在独立后台线程
//!   通过 `mpsc::channel` 异步执行，零阻塞 egui 主渲染帧；
//! - 严格遵循月光液态玻璃视觉体系与焦点感知节能铁律。

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontId, Margin, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, pos2, vec2,
};
use reqwest::blocking::Client;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use studio_rig::behavior::BehaviorEngine;
use studio_rig::container::read_soulrig_bytes;
use studio_rig::dynamics::GestureCrossfader;
use studio_rig::eval::{EvaluatedFrame, RigRuntime};
use studio_rig::gl_renderer::{
    DebugOverlayOptions, GlViewport, Material25DConfig, Render25DState, SoulRigGlRenderer,
};
use studio_rig::ik::IkChainDef;
use studio_rig::ir::{
    AmbientLightConfig, BodySide, DeformerKind, PARAM_ACCESSORY_CHAIN, PARAM_ACCESSORY_SWAY,
    PARAM_ANGLE_X, PARAM_ANGLE_Y, PARAM_ANGLE_Z, PARAM_ARM_L_ELBOW, PARAM_ARM_L_IK_WEIGHT,
    PARAM_ARM_L_IK_X, PARAM_ARM_L_IK_Y, PARAM_ARM_L_SHOULDER, PARAM_ARM_L_WRIST, PARAM_ARM_R_ELBOW,
    PARAM_ARM_R_IK_WEIGHT, PARAM_ARM_R_IK_X, PARAM_ARM_R_IK_Y, PARAM_ARM_R_SHOULDER,
    PARAM_ARM_R_WRIST, PARAM_BODY_ANGLE_X, PARAM_BODY_ANGLE_Y, PARAM_BODY_ANGLE_Z,
    PARAM_BODY_POS_X, PARAM_BODY_POS_Y, PARAM_BODY_SCALE, PARAM_BREATH, PARAM_BROW_L_ANGLE,
    PARAM_BROW_L_Y, PARAM_BROW_R_ANGLE, PARAM_BROW_R_Y, PARAM_CAT_EAR_L, PARAM_CAT_EAR_R,
    PARAM_CHEEK_BLUSH, PARAM_CHEEK_PUFF,
    PARAM_EYE_BALL_X, PARAM_EYE_BALL_Y, PARAM_EYE_HIGHLIGHT_X, PARAM_EYE_HIGHLIGHT_Y,
    PARAM_EYE_L_OPEN, PARAM_EYE_L_SMILE, PARAM_EYE_PUPIL_SCALE, PARAM_EYE_R_OPEN,
    PARAM_EYE_R_SMILE, PARAM_HAIR_BACK_C, PARAM_HAIR_BACK_C_TIP, PARAM_HAIR_BACK_L,
    PARAM_HAIR_BACK_L_TIP, PARAM_HAIR_BACK_R, PARAM_HAIR_BACK_R_TIP, PARAM_HAIR_FRONT,
    PARAM_HAIR_FRONT_Y, PARAM_HAIR_SIDE_L, PARAM_HAIR_SIDE_L_TIP, PARAM_HAIR_SIDE_R,
    PARAM_HAIR_SIDE_R_TIP, PARAM_HAND_L_GESTURE, PARAM_HAND_R_GESTURE, PARAM_MOUTH_FORM,
    PARAM_MOUTH_OPEN_Y, PARAM_MOUTH_PUCKER, PARAM_SKIRT_RUFFLE_INNER, PARAM_SKIRT_RUFFLE_MID,
    PARAM_SKIRT_RUFFLE_OUTER, PARAM_SKIRT_SWAY, PARAM_SKIRT_SWAY_Y,
    PARAM_SLEEVE_CUFF_L, PARAM_SLEEVE_CUFF_R, PARAM_TAIL_SWAY_1, PARAM_TAIL_SWAY_2,
    PARAM_TAIL_SWAY_3, Point2, SemanticPart, SoulRigDocument,
};
use studio_rig::motion::{ChannelMask, MotionBlendMode, MotionClip, MotionPlayer, builtin_motion_clips};
use studio_rig::physics::PhysicsSolver;
use studio_rig::plugins::RigPluginKind;
use studio_rig::raster::{Cpu25DPreviewConfig, CpuRasterizer};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::api::{CredentialProvider, Profile, encode_base64_standard};
use crate::audio_engine::{AudioBuffer, NativeAudioEngine, SAMPLE_RATE, decode_wav_pcm};
use crate::theme;

/// 灵动工坊专属月光浅碧强调色（与 `theme::ENTRY_TINTS[10]` 严格对齐）。
pub const RIG_MINT: Color32 = Color32::from_rgb(132, 224, 214);

const MAX_SOULRIG_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PSD_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DECOMPOSE_IMAGE_UPLOAD_BYTES: u64 = 24 * 1024 * 1024;
const DEFAULT_DECOMPOSE_TARGET_MAX_DIM: u32 = 1024;
const INDUSTRIAL_V3_DEFAULT_TARGET_MAX_DIM: u32 = 1536;
const DECOMPOSE_REQUEST_TIMEOUT_SECS: u64 = 660;
pub const PSD_DRAFT_HONEST_BANNER: &str = "快速预拆分层 .psd 草图供 Photoshop / Inochi Creator / Live2D Cubism 人工精修，不建议未经精修直接作为高定成品";
const MAX_TTS_WAV_BYTES: u64 = 32 * 1024 * 1024;
const LOCAL_TTS_ENDPOINT: &str = "http://127.0.0.1:8899/v1/audio/speech";
const LIP_SYNC_CLIP_KEY: &str = "soulrig_yanqing_tts";

// ============================================================================
// 与后端 `apps/studio-server/src/rig_routes.rs` 100% 对齐的 DTO
// ============================================================================

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectSummaryDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub canvas_width: u32,
    #[serde(default)]
    pub canvas_height: u32,
    #[serde(default)]
    pub layer_count: usize,
    #[serde(default)]
    pub mesh_count: usize,
    #[serde(default)]
    pub deformer_count: usize,
    #[serde(default)]
    pub physics_count: usize,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigLayerDetailDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub semantic: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub opacity: f32,
    #[serde(default)]
    pub draw_order: i32,
    #[serde(default)]
    pub clipping: bool,
    #[serde(default)]
    pub mask_meshes: Vec<String>,
    #[serde(default)]
    pub invert_mask: bool,
    #[serde(default)]
    pub vertex_count: usize,
    #[serde(default)]
    pub triangle_count: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectStatsDto {
    #[serde(default)]
    pub layer_count: usize,
    #[serde(default)]
    pub mesh_count: usize,
    #[serde(default)]
    pub deformer_count: usize,
    #[serde(default)]
    pub physics_count: usize,
    #[serde(default)]
    pub vertex_count: usize,
    #[serde(default)]
    pub triangle_count: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectDetailDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub canvas_width: u32,
    #[serde(default)]
    pub canvas_height: u32,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub layers: Vec<RigLayerDetailDto>,
    #[serde(default)]
    pub stats: RigProjectStatsDto,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginItemDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    pub kind: RigPluginKind,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub has_command: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginReloadReportDto {
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub updated: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub total_loaded: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportGifResultDto {
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub saved_path: String,
    #[serde(default)]
    pub byte_len: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub frames: usize,
    #[serde(default)]
    pub fps: u32,
    #[serde(default)]
    pub motion: String,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub asset_id: Option<String>,
    #[serde(default)]
    pub gallery_note: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPluginOutcomeDto {
    #[serde(default)]
    pub plugin_id: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub output_path: String,
    #[serde(default)]
    pub bytes_written: u64,
    #[serde(default)]
    pub stdout_tail: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeAuxReportDto {
    #[serde(default)]
    pub slot: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    #[serde(default)]
    pub scale: f32,
    #[serde(default)]
    pub ncc_score: f32,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeReportDto {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub had_transparent_bg: bool,
    #[serde(default)]
    pub layer_count: usize,
    #[serde(default)]
    pub cloud_profile_used: Option<String>,
    #[serde(default)]
    pub cloud_model_used: Option<String>,
    #[serde(default)]
    pub cloud_hits: usize,
    #[serde(default)]
    pub cloud_fallbacks: usize,
    #[serde(default)]
    pub aux_reports: Vec<DecomposeAuxReportDto>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigQcDto {
    #[serde(default)]
    pub psnr_db: f64,
    #[serde(default)]
    pub psnr_gate_db: f64,
    #[serde(default)]
    pub bright_fringe_ratio: f64,
    #[serde(default)]
    pub raw_bright_fringe_ratio: f64,
    #[serde(default)]
    pub edge_pixel_count: u64,
    #[serde(default)]
    pub bright_edge_pixel_count: u64,
    #[serde(default)]
    pub passed_gate: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigExportReceiptDto {
    #[serde(default)]
    pub bundle_dir: String,
    #[serde(default)]
    pub zip_file: String,
    #[serde(default)]
    pub manifest_file: String,
    #[serde(default)]
    pub layer_count: usize,
    #[serde(default)]
    pub qc: MicroRigQcDto,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopManifestSummaryDto {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub logical_width: u32,
    #[serde(default)]
    pub logical_height: u32,
    #[serde(default)]
    pub guard_band_px: u32,
    #[serde(default)]
    pub packed_width: u32,
    #[serde(default)]
    pub packed_height: u32,
    #[serde(default)]
    pub fps: u32,
    #[serde(default)]
    pub encoder: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopPackReceiptDto {
    #[serde(default)]
    pub bundle_dir: String,
    #[serde(default)]
    pub manifest_file: String,
    #[serde(default)]
    pub video_file: String,
    #[serde(default)]
    pub poster_file: String,
    #[serde(default)]
    pub video_bytes: u64,
    #[serde(default)]
    pub manifest: AvLoopManifestSummaryDto,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopStagePushReceiptDto {
    #[serde(default)]
    pub source_bundle_dir: String,
    #[serde(default)]
    pub target_stage_root: String,
    #[serde(default)]
    pub target_bundle_dir: String,
    #[serde(default)]
    pub active_pointer_file: String,
    #[serde(default)]
    pub total_bytes: u64,
}

/// Creative Studio v4.3 灵动工坊三大清晰工位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RigWorkstation {
    /// 工位 ①（默认主推）：二游级 12–18 层精品微动工坊（保原画 + 反混合去白边 + PSNR>=38dB 门禁）
    #[default]
    MicroMotion,
    /// 工位 ②：透明循环视频舞台工坊（首尾帧锁死 I2V + 双通道 Packed H.264/MP4 + AgentSoul 舞台推送）
    AlphaVideoStage,
    /// 工位 ③：PSD 80 层初稿拆分加速器（供 Photoshop / Inochi Creator / Live2D Cubism 人工精修）
    PsdDraftAccelerator,
}

impl RigWorkstation {
    pub const ALL: [Self; 3] = [
        Self::MicroMotion,
        Self::AlphaVideoStage,
        Self::PsdDraftAccelerator,
    ];

    pub fn pill_title(self) -> &'static str {
        match self {
            Self::MicroMotion => "① 精品微动立绘 (主推 · 保原画)",
            Self::AlphaVideoStage => "② 透明循环视频舞台",
            Self::PsdDraftAccelerator => "③ PSD 80层初稿拆分台",
        }
    }

    pub fn hover_desc(self) -> &'static str {
        match self {
            Self::MicroMotion => {
                "12–18 层二游级保原画精品微动：自动反混合去污染消除边缘白雾，量化 #080B12 亮边比与静态重拼 PSNR >= 38.0 dB，支持深黑底/宣纸底一键验边并导出标准 .microrig"
            }
            Self::AlphaVideoStage => {
                "首尾帧锁死 (first_frame = last_frame) 循环视频 I2V + 本机 FFmpeg 双通道 Packed H.264/MP4（左 RGB + 8px Guard Band + 右全分辨率 Alpha，.avloop）打包与一键推送到 AgentSoul 舞台"
            }
            Self::PsdDraftAccelerator => PSD_DRAFT_HONEST_BANNER,
        }
    }
}

// ============================================================================
// 枚举选项、参数元数据与表情预设
// ============================================================================

/// 全部可供手动标注的解剖学精细语义清单（完整覆盖 `ir.rs` 全部 102 个核心精细部位）。
const ALL_SEMANTIC_PARTS: [SemanticPart; 102] = [
    // 头身基础
    SemanticPart::Face,
    SemanticPart::Body,
    SemanticPart::Neck,
    SemanticPart::NeckShadow,
    SemanticPart::Ear,
    SemanticPart::EarLeft,
    SemanticPart::EarRight,
    SemanticPart::CatEarLeft,
    SemanticPart::CatEarRight,
    SemanticPart::CatEarBackLeft,
    SemanticPart::CatEarBackRight,
    SemanticPart::CatEarTuftLeft,
    SemanticPart::CatEarTuftRight,
    SemanticPart::Nose,
    SemanticPart::Blush,
    SemanticPart::Skirt,
    SemanticPart::SkirtRuffleOuter,
    SemanticPart::SkirtRuffleMid,
    SemanticPart::SkirtRuffleInner,
    SemanticPart::TailRoot,
    SemanticPart::TailMid,
    SemanticPart::TailTip,
    // 头发与配饰精细分区
    SemanticPart::HairFront,
    SemanticPart::HairFrontCenter,
    SemanticPart::HairFrontLeft,
    SemanticPart::HairFrontRight,
    SemanticPart::Ahoge,
    SemanticPart::HairShadow,
    SemanticPart::HairSide,
    SemanticPart::HairSideLeft,
    SemanticPart::HairSideRight,
    SemanticPart::HairSideInner,
    SemanticPart::HairSideInnerLeft,
    SemanticPart::HairSideInnerRight,
    SemanticPart::HairSideOuter,
    SemanticPart::HairSideOuterLeft,
    SemanticPart::HairSideOuterRight,
    SemanticPart::HairBack,
    SemanticPart::HairBackLeft,
    SemanticPart::HairBackCenter,
    SemanticPart::HairBackRight,
    SemanticPart::Accessory,
    SemanticPart::AccessoryChain,
    // 眉眼精细分层
    SemanticPart::Eyebrow,
    SemanticPart::EyebrowLeft,
    SemanticPart::EyebrowRight,
    SemanticPart::EyeWhite,
    SemanticPart::EyeWhiteLeft,
    SemanticPart::EyeWhiteRight,
    SemanticPart::EyeScleraShadow,
    SemanticPart::EyeScleraShadowLeft,
    SemanticPart::EyeScleraShadowRight,
    SemanticPart::EyeIris,
    SemanticPart::EyeIrisLeft,
    SemanticPart::EyeIrisRight,
    SemanticPart::EyePupil,
    SemanticPart::EyePupilLeft,
    SemanticPart::EyePupilRight,
    SemanticPart::EyeHighlight,
    SemanticPart::EyeHighlightLeft,
    SemanticPart::EyeHighlightRight,
    SemanticPart::EyeLash,
    SemanticPart::EyeLashLeft,
    SemanticPart::EyeLashRight,
    SemanticPart::EyeLashLower,
    SemanticPart::EyeLashLowerLeft,
    SemanticPart::EyeLashLowerRight,
    SemanticPart::EyelidSkinUpper,
    SemanticPart::EyelidSkinUpperLeft,
    SemanticPart::EyelidSkinUpperRight,
    SemanticPart::EyelidSkinLower,
    SemanticPart::EyelidSkinLowerLeft,
    SemanticPart::EyelidSkinLowerRight,
    SemanticPart::EyelidCrease,
    SemanticPart::EyelidCreaseLeft,
    SemanticPart::EyelidCreaseRight,
    // 口鼻细节
    SemanticPart::MouthInterior,
    SemanticPart::MouthUpperSkin,
    SemanticPart::MouthLowerSkin,
    SemanticPart::Teeth,
    SemanticPart::TeethUpper,
    SemanticPart::TeethLower,
    SemanticPart::Tongue,
    SemanticPart::MouthLip,
    // 手臂球形关节与手掌
    SemanticPart::ShoulderCap,
    SemanticPart::ShoulderCapLeft,
    SemanticPart::ShoulderCapRight,
    SemanticPart::ArmUpper,
    SemanticPart::ArmUpperLeft,
    SemanticPart::ArmUpperRight,
    SemanticPart::ArmForearm,
    SemanticPart::ArmForearmLeft,
    SemanticPart::ArmForearmRight,
    SemanticPart::SleeveCuff,
    SemanticPart::SleeveCuffLeft,
    SemanticPart::SleeveCuffRight,
    SemanticPart::ArmWrist,
    SemanticPart::ArmWristLeft,
    SemanticPart::ArmWristRight,
    SemanticPart::Hand,
    SemanticPart::HandLeft,
    SemanticPart::HandRight,
];

fn semantic_part_label(part: SemanticPart) -> &'static str {
    match part {
        SemanticPart::HairBack => "后发",
        SemanticPart::HairBackLeft => "左后发",
        SemanticPart::HairBackCenter => "中后发",
        SemanticPart::HairBackRight => "右后发",
        SemanticPart::HairSide => "侧发",
        SemanticPart::HairSideLeft => "左侧发",
        SemanticPart::HairSideRight => "右侧发",
        SemanticPart::HairSideInner => "内侧发",
        SemanticPart::HairSideInnerLeft => "左内侧发",
        SemanticPart::HairSideInnerRight => "右内侧发",
        SemanticPart::HairSideOuter => "外侧发",
        SemanticPart::HairSideOuterLeft => "左外侧发",
        SemanticPart::HairSideOuterRight => "右外侧发",
        SemanticPart::HairFront => "刘海/前发",
        SemanticPart::HairFrontCenter => "中刘海",
        SemanticPart::HairFrontLeft => "左刘海",
        SemanticPart::HairFrontRight => "右刘海",
        SemanticPart::Ahoge => "呆毛",
        SemanticPart::HairShadow => "刘海阴影",
        SemanticPart::Accessory => "头饰/发饰",
        SemanticPart::AccessoryChain => "配饰链条",
        SemanticPart::Body => "身体",
        SemanticPart::ShoulderCap => "肩球盖",
        SemanticPart::ShoulderCapLeft => "左肩球盖",
        SemanticPart::ShoulderCapRight => "右肩球盖",
        SemanticPart::Neck => "脖颈",
        SemanticPart::NeckShadow => "脖颈阴影",
        SemanticPart::ArmUpper => "上臂",
        SemanticPart::ArmUpperLeft => "左上臂",
        SemanticPart::ArmUpperRight => "右上臂",
        SemanticPart::ArmForearm => "前臂/手",
        SemanticPart::ArmForearmLeft => "左前臂/手",
        SemanticPart::ArmForearmRight => "右前臂/手",
        SemanticPart::SleeveCuff => "袖口",
        SemanticPart::SleeveCuffLeft => "左袖口",
        SemanticPart::SleeveCuffRight => "右袖口",
        SemanticPart::ArmWrist => "手腕",
        SemanticPart::ArmWristLeft => "左手腕",
        SemanticPart::ArmWristRight => "右手腕",
        SemanticPart::Hand => "手掌",
        SemanticPart::HandLeft => "左手掌",
        SemanticPart::HandRight => "右手掌",
        SemanticPart::HandGestureSlot { side, slot_index } => match (side, slot_index) {
            (BodySide::Left, 0) => "左手·自然",
            (BodySide::Left, 1) => "左手·挥手",
            (BodySide::Left, 2) => "左手·比心",
            (BodySide::Left, 3) => "左手·握拳",
            (BodySide::Left, 4) => "左手·指点",
            (BodySide::Left, 5) => "左手·托腮",
            (BodySide::Right, 0) => "右手·自然",
            (BodySide::Right, 1) => "右手·挥手",
            (BodySide::Right, 2) => "右手·比心",
            (BodySide::Right, 3) => "右手·握拳",
            (BodySide::Right, 4) => "右手·指点",
            (BodySide::Right, 5) => "右手·托腮",
            _ => "手势切换槽",
        },
        SemanticPart::Skirt => "裙摆/衣摆",
        SemanticPart::SkirtRuffleOuter => "外层裙边",
        SemanticPart::SkirtRuffleMid => "中层裙边",
        SemanticPart::SkirtRuffleInner => "内层裙边",
        SemanticPart::TailRoot => "尾根",
        SemanticPart::TailMid => "尾中段",
        SemanticPart::TailTip => "尾尖",
        SemanticPart::Ear => "耳朵",
        SemanticPart::EarLeft => "左耳",
        SemanticPart::EarRight => "右耳",
        SemanticPart::CatEarLeft => "左猫耳",
        SemanticPart::CatEarRight => "右猫耳",
        SemanticPart::CatEarBackLeft => "左后猫耳",
        SemanticPart::CatEarBackRight => "右后猫耳",
        SemanticPart::CatEarTuftLeft => "左耳毛簇",
        SemanticPart::CatEarTuftRight => "右耳毛簇",
        SemanticPart::Face => "脸部",
        SemanticPart::Eyebrow => "眉毛",
        SemanticPart::EyebrowLeft => "左眉",
        SemanticPart::EyebrowRight => "右眉",
        SemanticPart::EyeWhite => "眼白",
        SemanticPart::EyeWhiteLeft => "左眼白",
        SemanticPart::EyeWhiteRight => "右眼白",
        SemanticPart::EyeScleraShadow => "巩膜阴影",
        SemanticPart::EyeScleraShadowLeft => "左巩膜阴影",
        SemanticPart::EyeScleraShadowRight => "右巩膜阴影",
        SemanticPart::EyeIris => "瞳孔/虹膜",
        SemanticPart::EyeIrisLeft => "左瞳孔",
        SemanticPart::EyeIrisRight => "右瞳孔",
        SemanticPart::EyePupil => "瞳心",
        SemanticPart::EyePupilLeft => "左瞳心",
        SemanticPart::EyePupilRight => "右瞳心",
        SemanticPart::EyeHighlight => "眼高光",
        SemanticPart::EyeHighlightLeft => "左眼高光",
        SemanticPart::EyeHighlightRight => "右眼高光",
        SemanticPart::EyeLash => "睫毛/眼线",
        SemanticPart::EyeLashLeft => "左睫毛",
        SemanticPart::EyeLashRight => "右睫毛",
        SemanticPart::EyeLashLower => "下睫毛",
        SemanticPart::EyeLashLowerLeft => "左下睫毛",
        SemanticPart::EyeLashLowerRight => "右下睫毛",
        SemanticPart::EyelidSkinUpper => "上眼睑",
        SemanticPart::EyelidSkinUpperLeft => "左上眼睑",
        SemanticPart::EyelidSkinUpperRight => "右上眼睑",
        SemanticPart::EyelidSkinLower => "下眼睑",
        SemanticPart::EyelidSkinLowerLeft => "左下眼睑",
        SemanticPart::EyelidSkinLowerRight => "右下眼睑",
        SemanticPart::EyelidCrease => "双眼皮褶",
        SemanticPart::EyelidCreaseLeft => "左双眼皮褶",
        SemanticPart::EyelidCreaseRight => "右双眼皮褶",
        SemanticPart::Nose => "鼻子",
        SemanticPart::Blush => "腮红",
        SemanticPart::MouthInterior => "口腔",
        SemanticPart::MouthUpperSkin => "上唇皮肤",
        SemanticPart::MouthLowerSkin => "下唇皮肤",
        SemanticPart::Teeth => "牙齿",
        SemanticPart::TeethUpper => "上排牙",
        SemanticPart::TeethLower => "下排牙",
        SemanticPart::Tongue => "舌头",
        SemanticPart::MouthLip => "嘴唇",
        SemanticPart::Unknown => "未分类",
    }
}

fn semantic_part_slug(part: SemanticPart) -> String {
    if let SemanticPart::HandGestureSlot { side, slot_index } = part {
        let s = match side {
            BodySide::Left => "left",
            BodySide::Right => "right",
            BodySide::Center => "center",
        };
        return format!("hand_gesture_slot_{s}_{slot_index}");
    }
    serde_json::to_value(part)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn semantic_part_side_code(part: SemanticPart) -> &'static str {
    match part {
        SemanticPart::HairBackLeft
        | SemanticPart::HairSideLeft
        | SemanticPart::HairSideInnerLeft
        | SemanticPart::HairSideOuterLeft
        | SemanticPart::HairFrontLeft
        | SemanticPart::ShoulderCapLeft
        | SemanticPart::ArmUpperLeft
        | SemanticPart::ArmForearmLeft
        | SemanticPart::SleeveCuffLeft
        | SemanticPart::ArmWristLeft
        | SemanticPart::HandLeft
        | SemanticPart::HandGestureSlot {
            side: BodySide::Left,
            ..
        }
        | SemanticPart::EarLeft
        | SemanticPart::CatEarLeft
        | SemanticPart::CatEarBackLeft
        | SemanticPart::CatEarTuftLeft
        | SemanticPart::EyebrowLeft
        | SemanticPart::EyeWhiteLeft
        | SemanticPart::EyeScleraShadowLeft
        | SemanticPart::EyeIrisLeft
        | SemanticPart::EyePupilLeft
        | SemanticPart::EyeHighlightLeft
        | SemanticPart::EyeLashLeft
        | SemanticPart::EyeLashLowerLeft
        | SemanticPart::EyelidSkinUpperLeft
        | SemanticPart::EyelidSkinLowerLeft
        | SemanticPart::EyelidCreaseLeft => "L",
        SemanticPart::HairBackRight
        | SemanticPart::HairSideRight
        | SemanticPart::HairSideInnerRight
        | SemanticPart::HairSideOuterRight
        | SemanticPart::HairFrontRight
        | SemanticPart::ShoulderCapRight
        | SemanticPart::ArmUpperRight
        | SemanticPart::ArmForearmRight
        | SemanticPart::SleeveCuffRight
        | SemanticPart::ArmWristRight
        | SemanticPart::HandRight
        | SemanticPart::HandGestureSlot {
            side: BodySide::Right,
            ..
        }
        | SemanticPart::EarRight
        | SemanticPart::CatEarRight
        | SemanticPart::CatEarBackRight
        | SemanticPart::CatEarTuftRight
        | SemanticPart::EyebrowRight
        | SemanticPart::EyeWhiteRight
        | SemanticPart::EyeScleraShadowRight
        | SemanticPart::EyeIrisRight
        | SemanticPart::EyePupilRight
        | SemanticPart::EyeHighlightRight
        | SemanticPart::EyeLashRight
        | SemanticPart::EyeLashLowerRight
        | SemanticPart::EyelidSkinUpperRight
        | SemanticPart::EyelidSkinLowerRight
        | SemanticPart::EyelidCreaseRight => "R",
        _ => "C",
    }
}

fn semantic_part_with_side(part: SemanticPart, side: &str) -> SemanticPart {
    if let SemanticPart::HandGestureSlot { slot_index, .. } = part {
        let body_side = match side {
            "L" | "left" => BodySide::Left,
            "R" | "right" => BodySide::Right,
            _ => BodySide::Center,
        };
        return SemanticPart::HandGestureSlot {
            side: body_side,
            slot_index,
        };
    }
    let base = match part {
        SemanticPart::HairFrontLeft
        | SemanticPart::HairFrontRight
        | SemanticPart::HairFrontCenter => SemanticPart::HairFrontCenter,
        SemanticPart::HairBackLeft | SemanticPart::HairBackRight | SemanticPart::HairBackCenter => {
            SemanticPart::HairBack
        }
        SemanticPart::HairSideLeft | SemanticPart::HairSideRight => SemanticPart::HairSide,
        SemanticPart::HairSideInnerLeft | SemanticPart::HairSideInnerRight => {
            SemanticPart::HairSideInner
        }
        SemanticPart::HairSideOuterLeft | SemanticPart::HairSideOuterRight => {
            SemanticPart::HairSideOuter
        }
        SemanticPart::ShoulderCapLeft | SemanticPart::ShoulderCapRight => {
            SemanticPart::ShoulderCap
        }
        SemanticPart::SleeveCuffLeft | SemanticPart::SleeveCuffRight => SemanticPart::SleeveCuff,
        SemanticPart::ArmWristLeft | SemanticPart::ArmWristRight => SemanticPart::ArmWrist,
        SemanticPart::HandLeft | SemanticPart::HandRight => SemanticPart::Hand,
        SemanticPart::EarLeft | SemanticPart::EarRight => SemanticPart::Ear,
        SemanticPart::EyebrowLeft | SemanticPart::EyebrowRight => SemanticPart::Eyebrow,
        SemanticPart::EyeWhiteLeft | SemanticPart::EyeWhiteRight => SemanticPart::EyeWhite,
        SemanticPart::EyeScleraShadowLeft | SemanticPart::EyeScleraShadowRight => {
            SemanticPart::EyeScleraShadow
        }
        SemanticPart::EyeIrisLeft | SemanticPart::EyeIrisRight => SemanticPart::EyeIris,
        SemanticPart::EyePupilLeft | SemanticPart::EyePupilRight => SemanticPart::EyePupil,
        SemanticPart::EyeHighlightLeft | SemanticPart::EyeHighlightRight => {
            SemanticPart::EyeHighlight
        }
        SemanticPart::EyeLashLeft | SemanticPart::EyeLashRight => SemanticPart::EyeLash,
        SemanticPart::EyeLashLowerLeft | SemanticPart::EyeLashLowerRight => {
            SemanticPart::EyeLashLower
        }
        SemanticPart::EyelidSkinUpperLeft | SemanticPart::EyelidSkinUpperRight => {
            SemanticPart::EyelidSkinUpper
        }
        SemanticPart::EyelidSkinLowerLeft | SemanticPart::EyelidSkinLowerRight => {
            SemanticPart::EyelidSkinLower
        }
        SemanticPart::EyelidCreaseLeft | SemanticPart::EyelidCreaseRight => {
            SemanticPart::EyelidCrease
        }
        SemanticPart::ArmUpperLeft | SemanticPart::ArmUpperRight => SemanticPart::ArmUpper,
        SemanticPart::ArmForearmLeft | SemanticPart::ArmForearmRight => SemanticPart::ArmForearm,
        other => other,
    };
    match side {
        "L" | "left" => match base {
            SemanticPart::CatEarRight => SemanticPart::CatEarLeft,
            SemanticPart::CatEarBackRight => SemanticPart::CatEarBackLeft,
            SemanticPart::CatEarTuftRight => SemanticPart::CatEarTuftLeft,
            SemanticPart::HairFrontCenter => SemanticPart::HairFrontLeft,
            SemanticPart::HairBack => SemanticPart::HairBackLeft,
            SemanticPart::HairSide => SemanticPart::HairSideLeft,
            SemanticPart::HairSideInner => SemanticPart::HairSideInnerLeft,
            SemanticPart::HairSideOuter => SemanticPart::HairSideOuterLeft,
            SemanticPart::ShoulderCap => SemanticPart::ShoulderCapLeft,
            SemanticPart::SleeveCuff => SemanticPart::SleeveCuffLeft,
            SemanticPart::ArmWrist => SemanticPart::ArmWristLeft,
            SemanticPart::Hand => SemanticPart::HandLeft,
            SemanticPart::Ear => SemanticPart::EarLeft,
            SemanticPart::Eyebrow => SemanticPart::EyebrowLeft,
            SemanticPart::EyeWhite => SemanticPart::EyeWhiteLeft,
            SemanticPart::EyeScleraShadow => SemanticPart::EyeScleraShadowLeft,
            SemanticPart::EyeIris => SemanticPart::EyeIrisLeft,
            SemanticPart::EyePupil => SemanticPart::EyePupilLeft,
            SemanticPart::EyeHighlight => SemanticPart::EyeHighlightLeft,
            SemanticPart::EyeLash => SemanticPart::EyeLashLeft,
            SemanticPart::EyeLashLower => SemanticPart::EyeLashLowerLeft,
            SemanticPart::EyelidSkinUpper => SemanticPart::EyelidSkinUpperLeft,
            SemanticPart::EyelidSkinLower => SemanticPart::EyelidSkinLowerLeft,
            SemanticPart::EyelidCrease => SemanticPart::EyelidCreaseLeft,
            SemanticPart::ArmUpper => SemanticPart::ArmUpperLeft,
            SemanticPart::ArmForearm => SemanticPart::ArmForearmLeft,
            other => other,
        },
        "R" | "right" => match base {
            SemanticPart::CatEarLeft => SemanticPart::CatEarRight,
            SemanticPart::CatEarBackLeft => SemanticPart::CatEarBackRight,
            SemanticPart::CatEarTuftLeft => SemanticPart::CatEarTuftRight,
            SemanticPart::HairFrontCenter => SemanticPart::HairFrontRight,
            SemanticPart::HairBack => SemanticPart::HairBackRight,
            SemanticPart::HairSide => SemanticPart::HairSideRight,
            SemanticPart::HairSideInner => SemanticPart::HairSideInnerRight,
            SemanticPart::HairSideOuter => SemanticPart::HairSideOuterRight,
            SemanticPart::ShoulderCap => SemanticPart::ShoulderCapRight,
            SemanticPart::SleeveCuff => SemanticPart::SleeveCuffRight,
            SemanticPart::ArmWrist => SemanticPart::ArmWristRight,
            SemanticPart::Hand => SemanticPart::HandRight,
            SemanticPart::Ear => SemanticPart::EarRight,
            SemanticPart::Eyebrow => SemanticPart::EyebrowRight,
            SemanticPart::EyeWhite => SemanticPart::EyeWhiteRight,
            SemanticPart::EyeScleraShadow => SemanticPart::EyeScleraShadowRight,
            SemanticPart::EyeIris => SemanticPart::EyeIrisRight,
            SemanticPart::EyePupil => SemanticPart::EyePupilRight,
            SemanticPart::EyeHighlight => SemanticPart::EyeHighlightRight,
            SemanticPart::EyeLash => SemanticPart::EyeLashRight,
            SemanticPart::EyeLashLower => SemanticPart::EyeLashLowerRight,
            SemanticPart::EyelidSkinUpper => SemanticPart::EyelidSkinUpperRight,
            SemanticPart::EyelidSkinLower => SemanticPart::EyelidSkinLowerRight,
            SemanticPart::EyelidCrease => SemanticPart::EyelidCreaseRight,
            SemanticPart::ArmUpper => SemanticPart::ArmUpperRight,
            SemanticPart::ArmForearm => SemanticPart::ArmForearmRight,
            other => other,
        },
        _ => base,
    }
}

fn semantic_part_supports_sides(part: SemanticPart) -> bool {
    semantic_part_with_side(part, "L") != semantic_part_with_side(part, "R")
}

fn side_api_value(code: &str) -> &'static str {
    match code {
        "L" => "left",
        "R" => "right",
        _ => "center",
    }
}

fn plugin_kind_badge(kind: RigPluginKind) -> (&'static str, Color32) {
    match kind {
        RigPluginKind::SemanticPack => ("语义包", theme::ACCENT),
        RigPluginKind::RigPreset => ("绑定预设", RIG_MINT),
        RigPluginKind::Exporter => ("导出器", theme::LAVENDER),
        RigPluginKind::Decomposer => ("拆层器", theme::WARN),
    }
}

/// 分类参数滑块面板四分组定义。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ParamSliderCategory {
    #[default]
    HeadGaze,
    FaceExpr,
    BodyArms,
    PhysicsOut,
}

impl ParamSliderCategory {
    const ALL: [Self; 4] = [
        Self::HeadGaze,
        Self::FaceExpr,
        Self::BodyArms,
        Self::PhysicsOut,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::HeadGaze => "头部与追视",
            Self::FaceExpr => "五官与表情",
            Self::BodyArms => "躯干与手臂",
            Self::PhysicsOut => "物理输出",
        }
    }

    const fn sliders(self) -> &'static [(&'static str, &'static str, f32, f32, f32)] {
        match self {
            Self::HeadGaze => &PARAM_SLIDERS_HEAD_GAZE,
            Self::FaceExpr => &PARAM_SLIDERS_FACE_EXPR,
            Self::BodyArms => &PARAM_SLIDERS_BODY_ARMS,
            Self::PhysicsOut => &PARAM_SLIDERS_PHYSICS_OUT,
        }
    }
}

/// 头部与追视参数滑块：(param_id, 中文标题, 默认范围 min, max, default)
const PARAM_SLIDERS_HEAD_GAZE: [(&str, &str, f32, f32, f32); 7] = [
    (PARAM_ANGLE_X, "头部左右转 X", -30.0, 30.0, 0.0),
    (PARAM_ANGLE_Y, "头部仰俯 Y", -30.0, 30.0, 0.0),
    (PARAM_ANGLE_Z, "头部歪头 Z", -30.0, 30.0, 0.0),
    (PARAM_EYE_BALL_X, "视线左右 X", -1.0, 1.0, 0.0),
    (PARAM_EYE_BALL_Y, "视线上下 Y", -1.0, 1.0, 0.0),
    (PARAM_EYE_HIGHLIGHT_X, "眼高光微移 X", -1.0, 1.0, 0.0),
    (PARAM_EYE_HIGHLIGHT_Y, "眼高光微移 Y", -1.0, 1.0, 0.0),
];

/// 五官与表情参数滑块
const PARAM_SLIDERS_FACE_EXPR: [(&str, &str, f32, f32, f32); 14] = [
    (PARAM_EYE_L_OPEN, "左眼开合", 0.0, 1.0, 1.0),
    (PARAM_EYE_R_OPEN, "右眼开合", 0.0, 1.0, 1.0),
    (PARAM_EYE_L_SMILE, "左眼笑眼", 0.0, 1.0, 0.0),
    (PARAM_EYE_R_SMILE, "右眼笑眼", 0.0, 1.0, 0.0),
    (PARAM_EYE_PUPIL_SCALE, "瞳孔缩放", -1.0, 1.0, 0.0),
    (PARAM_BROW_L_Y, "左眉高低", -1.0, 1.0, 0.0),
    (PARAM_BROW_R_Y, "右眉高低", -1.0, 1.0, 0.0),
    (PARAM_BROW_L_ANGLE, "左眉角度", -1.0, 1.0, 0.0),
    (PARAM_BROW_R_ANGLE, "右眉角度", -1.0, 1.0, 0.0),
    (PARAM_CHEEK_BLUSH, "脸颊绯红", 0.0, 1.0, 0.0),
    (PARAM_CHEEK_PUFF, "鼓腮", 0.0, 1.0, 0.0),
    (PARAM_MOUTH_OPEN_Y, "嘴巴张开", 0.0, 1.0, 0.0),
    (PARAM_MOUTH_FORM, "嘴型微笑", -1.0, 1.0, 0.0),
    (PARAM_MOUTH_PUCKER, "嘟嘴", 0.0, 1.0, 0.0),
];

/// 躯干与手臂参数滑块
const PARAM_SLIDERS_BODY_ARMS: [(&str, &str, f32, f32, f32); 15] = [
    (PARAM_BREATH, "胸腔呼吸", 0.0, 1.0, 0.0),
    (PARAM_BODY_ANGLE_X, "身体左右 X", -10.0, 10.0, 0.0),
    (PARAM_BODY_ANGLE_Y, "身体俯仰 Y", -10.0, 10.0, 0.0),
    (PARAM_BODY_ANGLE_Z, "身体摇摆 Z", -10.0, 10.0, 0.0),
    (PARAM_BODY_POS_X, "身体平移 X", -10.0, 10.0, 0.0),
    (PARAM_BODY_POS_Y, "身体平移 Y", -10.0, 10.0, 0.0),
    (PARAM_BODY_SCALE, "身体缩放", 0.85, 1.15, 1.0),
    (PARAM_ARM_L_SHOULDER, "左肩抬举", -90.0, 90.0, 0.0),
    (PARAM_ARM_R_SHOULDER, "右肩抬举", -90.0, 90.0, 0.0),
    (PARAM_ARM_L_ELBOW, "左肘弯曲", -90.0, 90.0, 0.0),
    (PARAM_ARM_R_ELBOW, "右肘弯曲", -90.0, 90.0, 0.0),
    (PARAM_ARM_L_WRIST, "左腕旋转", -60.0, 60.0, 0.0),
    (PARAM_ARM_R_WRIST, "右腕旋转", -60.0, 60.0, 0.0),
    (PARAM_HAND_L_GESTURE, "左手势槽", 0.0, 5.0, 0.0),
    (PARAM_HAND_R_GESTURE, "右手势槽", 0.0, 5.0, 0.0),
];

/// 物理输出参数滑块（发丝/配饰/袖口/裙摆/猫耳/猫尾实时二级物理输出）
const PARAM_SLIDERS_PHYSICS_OUT: [(&str, &str, f32, f32, f32); 26] = [
    (PARAM_HAIR_FRONT, "前发摆动 X", -1.0, 1.0, 0.0),
    (PARAM_HAIR_FRONT_Y, "前发弹跳 Y", -1.0, 1.0, 0.0),
    (PARAM_HAIR_SIDE_L, "左侧发摆动", -1.0, 1.0, 0.0),
    (PARAM_HAIR_SIDE_L_TIP, "左侧发梢", -1.0, 1.0, 0.0),
    (PARAM_HAIR_SIDE_R, "右侧发摆动", -1.0, 1.0, 0.0),
    (PARAM_HAIR_SIDE_R_TIP, "右侧发梢", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_L, "左后发摆动", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_L_TIP, "左后发梢", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_C, "中后发摆动", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_C_TIP, "中后发梢", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_R, "右后发摆动", -1.0, 1.0, 0.0),
    (PARAM_HAIR_BACK_R_TIP, "右后发梢", -1.0, 1.0, 0.0),
    (PARAM_CAT_EAR_L, "左猫耳抖动", -1.0, 1.0, 0.0),
    (PARAM_CAT_EAR_R, "右猫耳抖动", -1.0, 1.0, 0.0),
    (PARAM_TAIL_SWAY_1, "尾根摆动", -1.0, 1.0, 0.0),
    (PARAM_TAIL_SWAY_2, "尾中段摆动", -1.0, 1.0, 0.0),
    (PARAM_TAIL_SWAY_3, "尾尖摆动", -1.0, 1.0, 0.0),
    (PARAM_ACCESSORY_SWAY, "发饰摇摆", -1.0, 1.0, 0.0),
    (PARAM_ACCESSORY_CHAIN, "配饰链摆", -1.0, 1.0, 0.0),
    (PARAM_SLEEVE_CUFF_L, "左袖口摆动", -1.0, 1.0, 0.0),
    (PARAM_SLEEVE_CUFF_R, "右袖口摆动", -1.0, 1.0, 0.0),
    (PARAM_SKIRT_SWAY, "裙摆摇曳 X", -1.0, 1.0, 0.0),
    (PARAM_SKIRT_SWAY_Y, "裙摆弹跳 Y", -1.0, 1.0, 0.0),
    (PARAM_SKIRT_RUFFLE_OUTER, "外层裙边摆动", -1.0, 1.0, 0.0),
    (PARAM_SKIRT_RUFFLE_MID, "中层裙边摆动", -1.0, 1.0, 0.0),
    (PARAM_SKIRT_RUFFLE_INNER, "内层裙边摆动", -1.0, 1.0, 0.0),
];

/// 5 组内置快捷表情预设。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickExpression {
    Neutral,
    Smile,
    Wink,
    Surprised,
    Thinking,
}

impl QuickExpression {
    const ALL: [Self; 5] = [
        Self::Neutral,
        Self::Smile,
        Self::Wink,
        Self::Surprised,
        Self::Thinking,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Neutral => "自然",
            Self::Smile => "微笑",
            Self::Wink => "眨眼",
            Self::Surprised => "惊喜",
            Self::Thinking => "思索",
        }
    }

    /// 返回该快捷表情的目标参数覆盖表。
    pub fn target_params(self) -> Vec<(&'static str, f32)> {
        match self {
            Self::Neutral => vec![
                (PARAM_ANGLE_X, 0.0),
                (PARAM_ANGLE_Y, 0.0),
                (PARAM_ANGLE_Z, 0.0),
                (PARAM_EYE_L_OPEN, 1.0),
                (PARAM_EYE_R_OPEN, 1.0),
                (PARAM_EYE_BALL_X, 0.0),
                (PARAM_EYE_BALL_Y, 0.0),
                (PARAM_BROW_L_Y, 0.0),
                (PARAM_BROW_R_Y, 0.0),
                (PARAM_MOUTH_OPEN_Y, 0.0),
                (PARAM_MOUTH_FORM, 0.25),
            ],
            Self::Smile => vec![
                (PARAM_ANGLE_X, 4.0),
                (PARAM_ANGLE_Y, 2.0),
                (PARAM_ANGLE_Z, 5.5),
                (PARAM_EYE_L_OPEN, 0.88),
                (PARAM_EYE_R_OPEN, 0.88),
                (PARAM_BROW_L_Y, 0.35),
                (PARAM_BROW_R_Y, 0.35),
                (PARAM_MOUTH_OPEN_Y, 0.32),
                (PARAM_MOUTH_FORM, 0.92),
            ],
            Self::Wink => vec![
                (PARAM_ANGLE_X, -6.0),
                (PARAM_ANGLE_Z, -7.0),
                (PARAM_EYE_L_OPEN, 0.0),
                (PARAM_EYE_R_OPEN, 1.0),
                (PARAM_BROW_L_Y, -0.15),
                (PARAM_BROW_R_Y, 0.40),
                (PARAM_MOUTH_OPEN_Y, 0.20),
                (PARAM_MOUTH_FORM, 0.80),
            ],
            Self::Surprised => vec![
                (PARAM_ANGLE_X, 0.0),
                (PARAM_ANGLE_Y, 6.0),
                (PARAM_ANGLE_Z, 0.0),
                (PARAM_EYE_L_OPEN, 1.0),
                (PARAM_EYE_R_OPEN, 1.0),
                (PARAM_BROW_L_Y, 0.85),
                (PARAM_BROW_R_Y, 0.85),
                (PARAM_MOUTH_OPEN_Y, 0.78),
                (PARAM_MOUTH_FORM, -0.15),
            ],
            Self::Thinking => vec![
                (PARAM_ANGLE_X, 11.0),
                (PARAM_ANGLE_Y, 5.0),
                (PARAM_ANGLE_Z, -8.0),
                (PARAM_EYE_L_OPEN, 0.82),
                (PARAM_EYE_R_OPEN, 0.82),
                (PARAM_EYE_BALL_X, 0.55),
                (PARAM_EYE_BALL_Y, 0.38),
                (PARAM_BROW_L_Y, 0.30),
                (PARAM_BROW_R_Y, -0.35),
                (PARAM_MOUTH_OPEN_Y, 0.05),
                (PARAM_MOUTH_FORM, -0.25),
            ],
        }
    }
}

/// GIF 导出动作预设选项。
const GIF_MOTION_OPTIONS: [(&str, &str); 5] = [
    ("showcase", "全能展示"),
    ("head_turn", "伪3D转头"),
    ("blink_smile", "眨眼微笑"),
    ("talk_lip_sync", "语流口型"),
    ("idle_breath", "静息呼吸"),
];

/// SoulRig v4 实时环境光色乘与舞台光效预设。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmbientLightPreset {
    Natural,
    Moonlight,
    CyanMorning,
    ObsidianCool,
}

impl AmbientLightPreset {
    const ALL: [Self; 4] = [
        Self::Natural,
        Self::Moonlight,
        Self::CyanMorning,
        Self::ObsidianCool,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Natural => "自然原色",
            Self::Moonlight => "星穹月夜",
            Self::CyanMorning => "天青晨光",
            Self::ObsidianCool => "玄曜冷光",
        }
    }

    const fn swatch_color(self) -> Color32 {
        match self {
            Self::Natural => Color32::from_rgb(236, 238, 246),
            Self::Moonlight => Color32::from_rgb(138, 168, 255),
            Self::CyanMorning => Color32::from_rgb(122, 232, 218),
            Self::ObsidianCool => Color32::from_rgb(176, 152, 248),
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Natural => Self::Moonlight,
            Self::Moonlight => Self::CyanMorning,
            Self::CyanMorning => Self::ObsidianCool,
            Self::ObsidianCool => Self::Natural,
        }
    }

    fn to_config(self) -> AmbientLightConfig {
        match self {
            Self::Natural => AmbientLightConfig::default(),
            Self::Moonlight => AmbientLightConfig {
                multiply: [0.84, 0.90, 1.06],
                screen: [0.02, 0.04, 0.11],
                bottom_fade_start: 0.90,
                bottom_fade_end: 1.0,
                rim_color: [0.52, 0.88, 0.92, 0.36],
            },
            Self::CyanMorning => AmbientLightConfig {
                multiply: [0.95, 1.02, 1.03],
                screen: [0.04, 0.08, 0.08],
                bottom_fade_start: 0.92,
                bottom_fade_end: 1.0,
                rim_color: [0.56, 0.95, 0.90, 0.28],
            },
            Self::ObsidianCool => AmbientLightConfig {
                multiply: [0.78, 0.84, 0.98],
                screen: [0.04, 0.03, 0.10],
                bottom_fade_start: 0.86,
                bottom_fade_end: 1.0,
                rim_color: [0.68, 0.56, 0.98, 0.42],
            },
        }
    }
}

/// 舞台 2-Bone Soft-IK 拖拽手臂侧别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IkArmSide {
    Left,
    Right,
}

/// 手势快捷切换控制对象：双臂联动 / 仅左手 / 仅右手。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GestureHandScope {
    Both,
    Left,
    Right,
}

impl GestureHandScope {
    const ALL: [Self; 3] = [Self::Both, Self::Left, Self::Right];

    const fn label(self) -> &'static str {
        match self {
            Self::Both => "联动",
            Self::Left => "左手",
            Self::Right => "右手",
        }
    }
}

/// SoulRig v4 6 套标准手势槽定义（严格对齐 80 层 PSD 与 `motion.rs` 0..=5 槽位）。
const HAND_GESTURE_SLOTS: [(u8, &str, &str); 6] = [
    (0, "自然", "自然放松手型（槽位 0）"),
    (1, "挥手", "张开五指挥手打招呼（槽位 1）"),
    (2, "比心", "指尖轻抵比心手势（槽位 2）"),
    (3, "握拳", "轻握小拳活力姿态（槽位 3）"),
    (4, "指点", "食指轻指解说姿态（槽位 4）"),
    (5, "托腮", "轻托下巴思索姿态（槽位 5）"),
];

/// 单图/三视图一键拆层运行模式：三视图 V5 (60-90层) / 工业v4 60-80层 / 工业31层 v3 / 端云精拆 / 纯本地极速。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecomposeModeChoice {
    TurnaroundV5,
    IndustrialV4,
    IndustrialV3,
    HybridCloud,
    LocalFast,
}

impl DecomposeModeChoice {
    const ALL: [Self; 5] = [
        Self::TurnaroundV5,
        Self::IndustrialV4,
        Self::IndustrialV3,
        Self::HybridCloud,
        Self::LocalFast,
    ];

    const fn api_value(self) -> &'static str {
        match self {
            Self::TurnaroundV5 => "turnaround_v5",
            Self::IndustrialV4 => "industrial_v4",
            Self::IndustrialV3 => "industrial_v3",
            Self::HybridCloud => "hybrid_cloud",
            Self::LocalFast => "local_fast",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::TurnaroundV5 => "三视图 V5 (60-90层)",
            Self::IndustrialV4 => "工业v4 60-80层",
            Self::IndustrialV3 => "工业31层 v3",
            Self::HybridCloud => "端云精拆",
            Self::LocalFast => "纯本地极速",
        }
    }

    const fn chip_label(self) -> &'static str {
        match self {
            Self::TurnaroundV5 => "三视图V5",
            Self::IndustrialV4 => "工业v4",
            Self::IndustrialV3 => "工业v3",
            Self::HybridCloud => "端云",
            Self::LocalFast => "本地",
        }
    }

    /// 是否会产生云端图像上传与外部 API 调用费用。
    /// `LocalFast` 与 `TurnaroundV5` 为纯本地免费模式，绝不上传原图。
    const fn uses_cloud(self) -> bool {
        !matches!(self, Self::LocalFast | Self::TurnaroundV5)
    }
}

/// 工业 31 层 v3 / 60-80 层 v4 五路遮挡完整底板胶囊元数据：(slot, 短名, 完整说明)
const INDUSTRIAL_V3_PLATES_META: [(&str, &str, &str); 5] = [
    ("hair_back_complete", "01 后发", "后发完整底板 (01_hair_back.png)"),
    ("head_clean_base", "02 净头", "秃顶无面头耳颈底板 (02_head_clean_base.png)"),
    ("torso_armless_clean", "03 躯干", "无发无臂躯干裙装底板 (03_torso_armless_clean.png)"),
    ("sclera_openmouth", "04 眼口", "净眼白与张口微笑底板 (04_sclera_openmouth.png)"),
    ("front_side_hair", "05 前发", "前刘海侧发与发饰底板 (05_front_side_hair.png)"),
];

fn decompose_mode_label(mode: &str) -> &str {
    match mode {
        "turnaround_v5" => "三视图 V5 (60-90层)",
        "industrial_v4" => "工业v4 60-80层",
        "industrial_v3" => "工业31层 v3",
        "hybrid_cloud" => "端云精拆",
        "local_fast" => "纯本地极速",
        "" => "默认模式",
        other => other,
    }
}

fn decompose_slot_label(slot: &str) -> &str {
    match slot {
        "turnaround_side_calibration" => "侧面 3D 代理壳校准",
        "turnaround_back_fusion" => "背面真实后发/猫耳/尾巴融合",
        "hair_back_complete" => "01 后发完整底板",
        "head_clean_base" => "02 净头颅底板",
        "torso_armless_clean" => "03 无臂躯干底板",
        "sclera_openmouth" => "04 眼白张口底板",
        "front_side_hair" => "05 前侧发饰底板",
        "face_clean" => "净脸底图",
        "eyes_sclera_clean" => "净眼白底图",
        "mouth_open_ref" => "张口参考",
        "hair_back_clean" => "净后发底图",
        "" => "未命名槽位",
        other => other,
    }
}

fn decompose_source_badge(source: &str) -> (&str, Color32) {
    match source {
        "turnaround_v5_multiview" => ("V5三视图融合", RIG_MINT),
        "industrial_v4_aligned" | "soulrig_v4_sam" => ("v4 SAM+ECC", RIG_MINT),
        "industrial_v3_aligned" | "seethrough_sam_v3" => ("SAM+ECC配准", RIG_MINT),
        "cloud_aligned" => ("云端配准", RIG_MINT),
        "local_fallback" => ("本地补全", theme::ACCENT),
        "cloud_rejected_fallback" => ("低相关回退", theme::WARN),
        "" => ("未知来源", theme::FAINT),
        other => (other, theme::DIM),
    }
}

fn is_industrial_v4_plugin(plugin: &RigPluginItemDto) -> bool {
    if plugin.kind != RigPluginKind::Decomposer {
        return false;
    }
    let id_low = plugin.id.trim().to_ascii_lowercase();
    if id_low == "soulrig-industrial-v4" || id_low == "seethrough-industrial-v4" {
        return true;
    }
    if plugin
        .config
        .get("industrial_engine")
        .and_then(|v| v.as_str())
        .is_some_and(|eng| {
            matches!(
                eng.trim().to_ascii_lowercase().as_str(),
                "soulrig_v4" | "seethrough_cloud_v4" | "industrial_v4"
            )
        })
    {
        return true;
    }
    if plugin
        .config
        .get("default_mode")
        .and_then(|v| v.as_str())
        .is_some_and(|m| m.eq_ignore_ascii_case("industrial_v4"))
    {
        return true;
    }
    if plugin
        .config
        .get("decomposer_script_v4")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    plugin
        .config
        .get("decomposer_script")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.to_ascii_lowercase().contains("soulrig_v4_industrial_decomposer.py"))
}

fn is_industrial_v3_plugin(plugin: &RigPluginItemDto) -> bool {
    plugin.kind == RigPluginKind::Decomposer
        && !is_industrial_v4_plugin(plugin)
        && (plugin.id == "seethrough-industrial-v3"
            || plugin
                .config
                .get("industrial_engine")
                .and_then(|v| v.as_str())
                == Some("seethrough_cloud_v3"))
}

fn is_sync_edit_format(edit_format: Option<&str>) -> bool {
    !matches!(
        edit_format.map(str::trim),
        Some("modelscopeAsync" | "modelscope_async")
    )
}

fn profile_supports_cloud_edit(profile: &Profile) -> bool {
    if profile.credential_configured != Some(true) {
        return false;
    }
    if profile.provider.eq_ignore_ascii_case("zhipu") {
        return false;
    }
    // 与服务端 `resolve_profile_edit_model` 严格对齐：空 models 能力表无法确认同步编辑能力
    if profile.models.is_empty() {
        return false;
    }
    profile
        .models
        .values()
        .any(|cap| cap.edit_support && is_sync_edit_format(cap.edit_format.as_deref()))
}

fn profile_available_edit_models(profile: &Profile) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |m: &str| {
        let trimmed = m.trim();
        if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
            out.push(trimmed.to_owned());
        }
    };
    let allows_sync = |cap: &crate::api::ModelCapabilities| {
        cap.edit_support && is_sync_edit_format(cap.edit_format.as_deref())
    };
    // 1. 优先列出 gpt-image-2.6-sunburst 与其他 sunburst 系列同步编辑模型（与服务端顺序一致）
    for (name, cap) in &profile.models {
        if name.eq_ignore_ascii_case("gpt-image-2.6-sunburst") && allows_sync(cap) {
            push_unique(name);
        }
    }
    for (name, cap) in &profile.models {
        if name.to_ascii_lowercase().contains("sunburst") && allows_sync(cap) {
            push_unique(name);
        }
    }
    // 2. 其次列出渠道默认模型（仅当在能力表中支持同步编辑时）
    let default_model = profile.model.trim();
    if !default_model.is_empty() {
        if let Some(cap) = profile.models.get(default_model) {
            if allows_sync(cap) {
                push_unique(default_model);
            }
        }
    }
    // 3. 其余所有支持同步编辑的模型
    for (name, cap) in &profile.models {
        if allows_sync(cap) {
            push_unique(name);
        }
    }
    out
}

fn format_profile_option_label(profile: &Profile) -> String {
    let base = if profile.label.trim().is_empty() {
        profile.id.as_str()
    } else {
        profile.label.trim()
    };
    let cred_tag = if profile.credential_configured == Some(true) {
        ""
    } else {
        " [未配密钥]"
    };
    if profile.provider.trim().is_empty() {
        format!("{base}{cred_tag}")
    } else {
        format!("{base} ({}){cred_tag}", profile.provider.trim())
    }
}

fn is_supported_decompose_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            e.eq_ignore_ascii_case("png")
                || e.eq_ignore_ascii_case("jpg")
                || e.eq_ignore_ascii_case("jpeg")
                || e.eq_ignore_ascii_case("webp")
        })
}

// ============================================================================
// 后台工作线程指令与事件模型
// ============================================================================

enum BgRequest {
    ListProjects {
        origin: String,
    },
    ListPlugins {
        origin: String,
    },
    ReloadPlugins {
        origin: String,
    },
    TogglePlugin {
        origin: String,
        plugin_id: String,
        enabled: bool,
    },
    CreateDemo {
        origin: String,
        name: String,
    },
    ImportPsd {
        origin: String,
        name: String,
        path: PathBuf,
    },
    LoadSoulrig {
        origin: String,
        project_id: String,
    },
    AutoRig {
        origin: String,
        project_id: String,
    },
    UpdateLayer {
        origin: String,
        project_id: String,
        layer_id: String,
        semantic: String,
        side: String,
        visible: bool,
    },
    SaveParameters {
        origin: String,
        project_id: String,
        values: HashMap<String, f32>,
    },
    SavePhysics {
        origin: String,
        project_id: String,
        group_id: Option<String>,
        stiffness: f32,
        damping: f32,
        wind: f32,
        gravity: f32,
    },
    ExportSoulrigToFile {
        origin: String,
        project_id: String,
        dest: PathBuf,
    },
    ExportPsdToFile {
        origin: String,
        project_id: String,
        dest: PathBuf,
    },
    ExportGif {
        origin: String,
        project_id: String,
        motion: String,
    },
    ExportPlugin {
        origin: String,
        project_id: String,
        plugin_id: String,
    },
    ExportMicroRig {
        origin: String,
        project_id: String,
        output_dir: Option<PathBuf>,
        decontaminate_edges: bool,
    },
    AvLoopSubmitI2v {
        origin: String,
        profile_id: String,
        model: Option<String>,
        prompt: String,
        frame_job_id: String,
        frame_asset_id: String,
        duration_seconds: u32,
        fps: u32,
    },
    AvLoopPack {
        origin: String,
        name: String,
        source_video_path: Option<PathBuf>,
        png_sequence_dir: Option<PathBuf>,
        portrait_path: Option<PathBuf>,
        rig_id: Option<String>,
        key_color_hex: Option<String>,
        fps: u32,
        duration_seconds: u32,
        push_to_stage: bool,
        target_stage_dir: Option<PathBuf>,
    },
    AvLoopPushStage {
        origin: String,
        bundle_dir: PathBuf,
        target_stage_dir: Option<PathBuf>,
    },
}

enum BgReply {
    ProjectsLoaded(Result<Vec<RigProjectSummaryDto>, String>),
    PluginsLoaded(Result<(String, Vec<RigPluginItemDto>), String>),
    PluginsReloaded(Result<(RigPluginReloadReportDto, Vec<RigPluginItemDto>), String>),
    PluginToggled(Result<RigPluginItemDto, String>),
    ProjectCreated {
        label: &'static str,
        result: Result<RigProjectDetailDto, String>,
    },
    DecomposeCompleted {
        project: RigProjectDetailDto,
        report: DecomposeReportDto,
    },
    DecomposeFailed(String),
    MicroRigBuilt(Result<(RigProjectDetailDto, MicroRigExportReceiptDto), String>),
    MicroRigExported(Result<MicroRigExportReceiptDto, String>),
    AvLoopI2vSubmitted(Result<String, String>),
    AvLoopPacked(Result<(AvLoopPackReceiptDto, Option<AvLoopStagePushReceiptDto>), String>),
    AvLoopStagePushed(Result<AvLoopStagePushReceiptDto, String>),
    SoulrigLoaded {
        project_id: String,
        result: Result<SoulRigDocument, String>,
    },
    AutoRigFinished {
        project_id: String,
        result: Result<RigProjectDetailDto, String>,
    },
    LayerUpdated(Result<RigProjectDetailDto, String>),
    ParametersSaved(Result<RigProjectDetailDto, String>),
    PhysicsSaved(Result<RigProjectDetailDto, String>),
    FileExported {
        kind: &'static str,
        dest: PathBuf,
        result: Result<u64, String>,
    },
    GifExported(Result<ExportGifResultDto, String>),
    PluginExported(Result<ExportPluginOutcomeDto, String>),
    TtsAudioReady(Result<(AudioBuffer, Vec<f32>), String>),
}

// ============================================================================
// 语音口型实时播放会话
// ============================================================================

struct LipSyncSession {
    mono_f32: Vec<f32>,
    sample_rate: u32,
    duration_ms: u64,
    started_at: Instant,
    use_audio_engine: bool,
    label: String,
}

impl LipSyncSession {
    fn sample_window_at(&self, elapsed_ms: u64) -> Option<&[f32]> {
        if self.mono_f32.is_empty() || elapsed_ms >= self.duration_ms.saturating_add(60) {
            return None;
        }
        let center = ((elapsed_ms as u128 * self.sample_rate as u128) / 1000) as usize;
        if center >= self.mono_f32.len() {
            return None;
        }
        // 取 32ms 时间窗保证口型既灵敏又不抖动
        let window_samples = ((self.sample_rate as usize) * 32 / 1000).max(256);
        let start = center.saturating_sub(window_samples / 2);
        let end = (start + window_samples).min(self.mono_f32.len());
        Some(&self.mono_f32[start..end])
    }
}

// ============================================================================
// 状态主结构 `RigStudioState`
// ============================================================================

#[derive(Clone, Debug)]
struct PendingPhysicsEdit {
    group_id: Option<String>,
    wind: f32,
    gravity: f32,
    damping: f32,
    stiffness: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageBackdrop {
    /// 深黑验边底 `#080B12`（默认主推：一眼照出任何半透明白边残留，杜绝白底自欺欺人）
    ObsidianDark,
    /// 宣纸验边底 `#F4F1EA`（温润浅色宣纸环境验边）
    XuanPaper,
    /// 月光曜石舞台辉光底
    MoonNight,
    /// 透明棋盘格底
    Checkerboard,
}

impl StageBackdrop {
    pub fn rgb_color(self) -> Color32 {
        match self {
            Self::ObsidianDark => Color32::from_rgb(0x08, 0x0B, 0x12),
            Self::XuanPaper => Color32::from_rgb(0xF4, 0xF1, 0xEA),
            Self::MoonNight => Color32::from_rgb(10, 12, 28),
            Self::Checkerboard => Color32::from_rgb(36, 40, 56),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ObsidianDark => "深黑底 #080B12",
            Self::XuanPaper => "宣纸底 #F4F1EA",
            Self::MoonNight => "月光舞台",
            Self::Checkerboard => "棋盘格",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::ObsidianDark => Self::XuanPaper,
            Self::XuanPaper => Self::MoonNight,
            Self::MoonNight => Self::Checkerboard,
            Self::Checkerboard => Self::ObsidianDark,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BannerTone {
    Info,
    Ok,
    Warn,
    Err,
}

/// 待用户显式确认的云端图像上传 / API 计费操作。
#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingCloudAction {
    DecomposeImage {
        origin: String,
        path: PathBuf,
        mode: DecomposeModeChoice,
        target_max_dim: u32,
        profile_id: Option<String>,
        model: Option<String>,
        plugin_id: Option<String>,
    },
    AvLoopSubmitI2v {
        origin: String,
        profile_id: String,
        model: Option<String>,
        prompt: String,
        frame_job_id: String,
        frame_asset_id: String,
        duration_seconds: u32,
        fps: u32,
    },
}

pub struct RigStudioState {
    has_gl: bool,
    bg_tx: mpsc::Sender<BgRequest>,
    bg_rx: mpsc::Receiver<BgReply>,
    reply_tx: mpsc::Sender<BgReply>,
    credential_provider: Arc<dyn CredentialProvider>,

    initialized: bool,
    in_flight_ops: usize,
    decompose_in_flight: bool,
    tts_busy: bool,

    // 工程列表与当前加载模型
    projects: Vec<RigProjectSummaryDto>,
    selected_project_id: String,
    active_doc: Option<Arc<SoulRigDocument>>,
    runtime: RigRuntime,
    base_params: HashMap<String, f32>,
    physics: PhysicsSolver,
    behavior: BehaviorEngine,
    motion_player: MotionPlayer,

    // 快捷表情平滑过渡
    active_expression: Option<QuickExpression>,
    expr_targets: HashMap<String, f32>,
    expr_lerping: bool,

    // SoulRig v4：舞台 2-Bone Soft-IK 拖手、6 套手势 80ms 挤压拉伸过渡与环境光色乘
    soft_ik_enabled: bool,
    ik_auto_return: bool,
    ik_dragging_arm: Option<IkArmSide>,
    ik_returning_l: bool,
    ik_returning_r: bool,
    gesture_hand_scope: GestureHandScope,
    gesture_target_l: u8,
    gesture_target_r: u8,
    gesture_l: GestureCrossfader,
    gesture_r: GestureCrossfader,
    ambient_preset: AmbientLightPreset,
    /// 次世代 2.5D NPR 二次元类 3D 光影实时调校参数
    material_25d: Material25DConfig,
    /// 分类参数滑块面板当前激活分类
    param_category: ParamSliderCategory,
    /// 图层语义修改后尚未触发重绑的未应用变更计数
    semantic_dirty_layers: usize,

    // 物理微调 UI 缓存与下一帧零拷贝待应用队列
    selected_physics_group: Option<String>,
    phys_wind: f32,
    phys_gravity: f32,
    phys_damping: f32,
    phys_stiffness: f32,
    pending_physics_edit: Option<PendingPhysicsEdit>,
    wind_gust_timer: f32,

    // 热加载插件列表与重载报告
    plugins_dir: String,
    plugins: Vec<RigPluginItemDto>,
    last_reload_summary: String,

    // OpenGL 渲染器与 CPU 回退纹理
    gl_renderer: Arc<Mutex<Option<SoulRigGlRenderer>>>,
    gl_init_error: Arc<Mutex<Option<String>>>,
    cpu_rasterizer: Option<CpuRasterizer>,
    cpu_rasterizer_error: Option<String>,
    cpu_preview_tex: Option<TextureHandle>,
    last_cpu_render_at: Instant,

    // 舞台相机与调试选项
    stage_zoom: f32,
    stage_pan: Point2,
    stage_backdrop: StageBackdrop,
    debug_overlay: DebugOverlayOptions,
    auto_idle_enabled: bool,
    gaze_follow_enabled: bool,
    stage_interacting: bool,

    // 实时 FPS 统计
    fps_ema: f32,
    last_frame_instant: Option<Instant>,

    // 语音口型联调
    tts_text: String,
    lip_sync: Option<LipSyncSession>,
    lip_level_display: f32,

    // 工业导出状态
    gif_motion_idx: usize,
    last_export_summary: String,

    // 单图一键拆层模式、热插拔云端配置与最近一次配准质量报告
    decompose_mode: DecomposeModeChoice,
    decompose_mode_user_locked: bool,
    plugins_loaded: bool,
    available_industrial_plugin_hint: Option<String>,
    selected_profile_id: String,
    decompose_model: String,
    selected_decomposer_plugin_id: String,
    last_decompose_report: Option<DecomposeReportDto>,
    decompose_report_expanded: bool,
    recent_decompose_warn_project: Option<(String, usize)>,

    // 云端图像上传与 API 费用确认弹窗状态
    pending_cloud_action: Option<PendingCloudAction>,
    cloud_upload_session_approved: bool,
    cloud_consent_remember_checked: bool,

    // v4.3 三大工位状态：工位 ① 精品微动 / 工位 ② 透明循环视频舞台 / 工位 ③ PSD 80层初稿拆分台
    pub workstation: RigWorkstation,
    last_microrig_receipt: Option<MicroRigExportReceiptDto>,
    avloop_frame_job_id: String,
    avloop_frame_asset_id: String,
    avloop_loop_prompt: String,
    avloop_key_color_hex: String,
    avloop_fps: u32,
    avloop_duration_secs: u32,
    avloop_auto_push_stage: bool,
    avloop_target_stage_dir: String,
    last_avloop_pack: Option<AvLoopPackReceiptDto>,
    last_avloop_push: Option<AvLoopStagePushReceiptDto>,

    // 状态提示条
    banner_tone: BannerTone,
    banner_text: String,
}

impl RigStudioState {
    pub fn new(has_gl: bool, credentials: Arc<dyn CredentialProvider>) -> Self {
        let (bg_tx, bg_rx_worker) = mpsc::channel::<BgRequest>();
        let (reply_tx, bg_rx) = mpsc::channel::<BgReply>();
        let reply_tx_shared = reply_tx.clone();
        let worker_credentials = Arc::clone(&credentials);

        let _ = thread::Builder::new()
            .name("studio-rig-worker".to_owned())
            .spawn(move || rig_bg_worker_loop(bg_rx_worker, reply_tx, worker_credentials));

        Self {
            has_gl,
            bg_tx,
            bg_rx,
            reply_tx: reply_tx_shared,
            credential_provider: credentials,
            initialized: false,
            in_flight_ops: 0,
            decompose_in_flight: false,
            tts_busy: false,
            projects: Vec::new(),
            selected_project_id: String::new(),
            active_doc: None,
            runtime: RigRuntime::default(),
            base_params: HashMap::new(),
            physics: PhysicsSolver::default(),
            behavior: BehaviorEngine::default(),
            motion_player: MotionPlayer::new(),
            active_expression: Some(QuickExpression::Neutral),
            expr_targets: HashMap::new(),
            expr_lerping: false,
            soft_ik_enabled: false,
            ik_auto_return: true,
            ik_dragging_arm: None,
            ik_returning_l: false,
            ik_returning_r: false,
            gesture_hand_scope: GestureHandScope::Both,
            gesture_target_l: 0,
            gesture_target_r: 0,
            gesture_l: GestureCrossfader::new(0.0, 0.08),
            gesture_r: GestureCrossfader::new(0.0, 0.08),
            ambient_preset: AmbientLightPreset::Natural,
            material_25d: Material25DConfig::default(),
            param_category: ParamSliderCategory::HeadGaze,
            semantic_dirty_layers: 0,
            selected_physics_group: None,
            phys_wind: 0.0,
            phys_gravity: 1.0,
            phys_damping: 5.5,
            phys_stiffness: 1.0,
            pending_physics_edit: None,
            wind_gust_timer: 0.0,
            plugins_dir: String::new(),
            plugins: Vec::new(),
            last_reload_summary: String::new(),
            gl_renderer: Arc::new(Mutex::new(None)),
            gl_init_error: Arc::new(Mutex::new(None)),
            cpu_rasterizer: None,
            cpu_rasterizer_error: None,
            cpu_preview_tex: None,
            last_cpu_render_at: Instant::now() - Duration::from_secs(1),
            stage_zoom: 0.96,
            stage_pan: [0.0, 0.0],
            stage_backdrop: StageBackdrop::ObsidianDark,
            debug_overlay: DebugOverlayOptions::default(),
            auto_idle_enabled: true,
            gaze_follow_enabled: true,
            stage_interacting: false,
            fps_ema: 60.0,
            last_frame_instant: None,
            tts_text: "你好，欢迎来到纯 Rust 实时灵动绑定工坊！".to_owned(),
            lip_sync: None,
            lip_level_display: 0.0,
            gif_motion_idx: 0,
            last_export_summary: String::new(),
            decompose_mode: DecomposeModeChoice::LocalFast,
            decompose_mode_user_locked: false,
            plugins_loaded: false,
            available_industrial_plugin_hint: None,
            selected_profile_id: String::new(),
            decompose_model: String::new(),
            selected_decomposer_plugin_id: String::new(),
            last_decompose_report: None,
            decompose_report_expanded: true,
            recent_decompose_warn_project: None,
            pending_cloud_action: None,
            cloud_upload_session_approved: false,
            cloud_consent_remember_checked: false,
            workstation: RigWorkstation::MicroMotion,
            last_microrig_receipt: None,
            avloop_frame_job_id: String::new(),
            avloop_frame_asset_id: String::new(),
            avloop_loop_prompt: "2D live illustration idle loop, locked static camera, gentle breathing, subtle hair sway, blink once and return to exact starting pose, seamless loop".to_owned(),
            avloop_key_color_hex: String::new(),
            avloop_fps: 24,
            avloop_duration_secs: 4,
            avloop_auto_push_stage: true,
            avloop_target_stage_dir: String::new(),
            last_avloop_pack: None,
            last_avloop_push: None,
            banner_tone: BannerTone::Info,
            banner_text: "欢迎进入灵动工坊 v4.3：主推「① 精品微动立绘」保原画零糊脸拆层，支持 #080B12 深黑底 / #F4F1EA 宣纸底一键验边！".to_owned(),
        }
    }

    /// 首次切入「灵动工坊」时自动拉取工程与插件列表。
    pub fn on_enter(&mut self, origin: &str) {
        if !self.initialized {
            self.initialized = true;
            self.refresh_all(origin);
        }
    }

    pub fn refresh_all(&mut self, origin: &str) {
        self.send_bg(BgRequest::ListProjects {
            origin: origin.to_owned(),
        });
        self.send_bg(BgRequest::ListPlugins {
            origin: origin.to_owned(),
        });
    }

    pub fn has_active_document(&self) -> bool {
        self.active_doc.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight_ops > 0 || self.tts_busy || self.decompose_in_flight
    }

    pub fn is_lip_sync_playing(&self) -> bool {
        self.lip_sync.is_some()
    }

    pub fn is_interacting(&self) -> bool {
        self.stage_interacting
            || self.wind_gust_timer > 0.01
            || self.expr_lerping
            || self.ik_dragging_arm.is_some()
            || self.ik_returning_l
            || self.ik_returning_r
            || self.gesture_l.is_transitioning()
            || self.gesture_r.is_transitioning()
            || self.motion_player.active_clip().is_some_and(|c| !c.looping)
            || self.pending_physics_edit.is_some()
    }

    pub fn active_project_summary_text(&self) -> Option<String> {
        self.active_doc
            .as_ref()
            .map(|d| format!("{} ({})", d.name, d.id))
    }

    /// 在 `eframe::App::on_exit(Some(gl))` 中释放 OpenGL 着色器/VAO/FBO/纹理资源，零显存泄漏。
    pub fn destroy_gl(&mut self, gl: &eframe::glow::Context) {
        if let Ok(mut guard) = self.gl_renderer.lock() {
            if let Some(renderer) = guard.take() {
                renderer.destroy(gl);
            }
        }
    }

    fn send_bg(&mut self, req: BgRequest) {
        if self.bg_tx.send(req).is_ok() {
            self.in_flight_ops = self.in_flight_ops.saturating_add(1);
        } else {
            self.in_flight_ops = 0;
            self.set_banner(
                BannerTone::Err,
                "灵动工坊后台工作线程已断开，请重启应用或刷新重试。",
            );
        }
    }

    fn set_banner(&mut self, tone: BannerTone, msg: impl Into<String>) {
        self.banner_tone = tone;
        self.banner_text = msg.into();
    }

    fn install_document(&mut self, doc: SoulRigDocument) {
        self.selected_project_id = doc.id.clone();
        self.runtime = RigRuntime::from_document(&doc);
        self.base_params = doc.default_param_map();
        if let Some(obj) = doc.metadata.get("current_params").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(num) = v.as_f64().filter(|n| n.is_finite()) {
                    let clamped = doc
                        .parameter_def(k)
                        .map(|p| p.clamp(num as f32))
                        .unwrap_or(num as f32);
                    self.base_params.insert(k.clone(), clamped);
                }
            }
        }
        self.physics = PhysicsSolver::from_document(&doc);
        let mut init_params = self.base_params.clone();
        self.physics.stabilize(&doc, &mut init_params);
        self.behavior = BehaviorEngine::new(doc.behavior.clone(), 0x50A1_716E_2026_1204);
        self.behavior.config.blink_enabled = self.auto_idle_enabled;
        self.behavior.config.breath_enabled = self.auto_idle_enabled;
        self.behavior.config.gaze_follow_enabled = self.gaze_follow_enabled;

        // 同步物理滑块显示值并清空旧模型的待应用编辑
        self.selected_physics_group = None;
        self.pending_physics_edit = None;
        self.sync_physics_sliders_from_doc(&doc);

        // 重建 CPU 回退光栅器（若无 GL 时即用；失败时缓存错误标志不再每帧重复解码）
        self.cpu_rasterizer = None;
        self.cpu_rasterizer_error = None;
        if !self.has_gl || self.gl_init_error.lock().ok().is_some_and(|e| e.is_some()) {
            match CpuRasterizer::from_document(&doc) {
                Ok(raster) => self.cpu_rasterizer = Some(raster),
                Err(err) => {
                    self.cpu_rasterizer_error = Some(format!("CPU 软光栅初始化失败：{err}"));
                }
            }
        }
        self.cpu_preview_tex = None;
        self.expr_lerping = false;
        self.expr_targets.clear();
        self.active_expression = Some(QuickExpression::Neutral);
        self.ik_dragging_arm = None;
        self.ik_returning_l = false;
        self.ik_returning_r = false;
        let gl = self
            .base_params
            .get(PARAM_HAND_L_GESTURE)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 5.0);
        let gr = self
            .base_params
            .get(PARAM_HAND_R_GESTURE)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 5.0);
        self.gesture_target_l = gl.round() as u8;
        self.gesture_target_r = gr.round() as u8;
        self.gesture_l = GestureCrossfader::new(gl, 0.08);
        self.gesture_r = GestureCrossfader::new(gr, 0.08);
        self.motion_player.stop(0.0);
        self.semantic_dirty_layers = 0;
        self.active_doc = Some(Arc::new(doc));
    }

    fn set_ambient_preset(&mut self, preset: AmbientLightPreset) {
        if self.ambient_preset != preset {
            self.ambient_preset = preset;
            self.cpu_preview_tex = None;
        }
    }

    fn trigger_hand_gesture(&mut self, slot: u8) {
        let clamped = slot.min(5);
        match self.gesture_hand_scope {
            GestureHandScope::Both => {
                self.gesture_target_l = clamped;
                self.gesture_target_r = clamped;
                self.gesture_l.set_target_slot(clamped as f32);
                self.gesture_r.set_target_slot(clamped as f32);
                self.base_params
                    .insert(PARAM_HAND_L_GESTURE.to_owned(), clamped as f32);
                self.base_params
                    .insert(PARAM_HAND_R_GESTURE.to_owned(), clamped as f32);
            }
            GestureHandScope::Left => {
                self.gesture_target_l = clamped;
                self.gesture_l.set_target_slot(clamped as f32);
                self.base_params
                    .insert(PARAM_HAND_L_GESTURE.to_owned(), clamped as f32);
            }
            GestureHandScope::Right => {
                self.gesture_target_r = clamped;
                self.gesture_r.set_target_slot(clamped as f32);
                self.base_params
                    .insert(PARAM_HAND_R_GESTURE.to_owned(), clamped as f32);
            }
        }
    }

    fn reset_arms_and_ik(&mut self) {
        self.ik_dragging_arm = None;
        self.ik_returning_l = true;
        self.ik_returning_r = true;
        self.base_params.insert(PARAM_ARM_L_WRIST.to_owned(), 0.0);
        self.base_params.insert(PARAM_ARM_R_WRIST.to_owned(), 0.0);
    }

    /// 播放内置 3D 动作：开启「鼠标追视」时通过 5 层混合器的 `GESTURE_PRESERVE_GAZE` 通道遮罩放行眼珠追视，绝不吞噬鼠标追视！
    fn play_motion_clip(&mut self, clip: MotionClip) {
        self.expr_lerping = false;
        self.ik_dragging_arm = None;
        if self.gaze_follow_enabled {
            self.motion_player.play_masked(
                clip,
                0.22,
                ChannelMask::GESTURE_PRESERVE_GAZE,
                MotionBlendMode::Overwrite,
            );
        } else {
            self.motion_player.play(clip, 0.22);
        }
    }

    fn sync_physics_sliders_from_doc(&mut self, doc: &SoulRigDocument) {
        let group = match &self.selected_physics_group {
            Some(gid) => doc.physics_groups.iter().find(|g| &g.id == gid),
            None => doc.physics_groups.first(),
        };
        if let Some(g) = group {
            self.phys_wind = g.wind[0];
            self.phys_gravity = g.gravity[1];
            self.phys_damping = g.damping;
            let stiff = doc
                .metadata
                .get("physics_stiffness")
                .and_then(|v| v.get(&g.id))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .map(|v| (v as f32).clamp(0.1, 5.0))
                .unwrap_or_else(|| {
                    let movable = &g.particles[g.particles.len().min(1)..];
                    if movable.is_empty() {
                        1.0
                    } else {
                        let avg: f32 =
                            movable.iter().map(|p| p.acceleration).sum::<f32>() / movable.len() as f32;
                        avg.clamp(0.1, 5.0)
                    }
                });
            self.phys_stiffness = stiff;
        }
    }

    /// 消费所有后台线程消息（每帧由 `StudioApp::update` 调用）。
    pub fn poll(&mut self, origin: &str, audio_engine: &NativeAudioEngine) {
        while let Ok(reply) = self.bg_rx.try_recv() {
            match reply {
                BgReply::TtsAudioReady(res) => {
                    self.tts_busy = false;
                    match res {
                        Ok((buffer, mono_f32)) => {
                            let duration_ms = buffer.duration_ms.max(
                                ((mono_f32.len() as u64) * 1000) / (SAMPLE_RATE as u64).max(1),
                            );
                            audio_engine.load_clip_buffer(LIP_SYNC_CLIP_KEY, buffer);
                            audio_engine.play_clip(LIP_SYNC_CLIP_KEY, 0, 1.0, None);
                            self.lip_sync = Some(LipSyncSession {
                                mono_f32,
                                sample_rate: SAMPLE_RATE,
                                duration_ms,
                                started_at: Instant::now(),
                                use_audio_engine: true,
                                label: "砚青原声".to_owned(),
                            });
                            self.set_banner(
                                BannerTone::Ok,
                                format!("砚青原声已就绪（{:.1} 秒），正在实时驱动角色口型。", duration_ms as f32 / 1000.0),
                            );
                        }
                        Err(err) => {
                            self.set_banner(
                                BannerTone::Err,
                                format!("砚青原声合成失败：{err}（可点击「模拟语流测试」离线验证口型）"),
                            );
                        }
                    }
                }
                reply @ (BgReply::DecomposeCompleted { .. }
                | BgReply::DecomposeFailed(_)
                | BgReply::MicroRigBuilt(_)) => {
                    self.decompose_in_flight = false;
                    self.handle_rig_reply(origin, reply);
                }
                other => {
                    self.in_flight_ops = self.in_flight_ops.saturating_sub(1);
                    self.handle_rig_reply(origin, other);
                }
            }
        }
    }

    fn handle_rig_reply(&mut self, origin: &str, reply: BgReply) {
        match reply {
            BgReply::ProjectsLoaded(Ok(list)) => {
                self.projects = list;
                if self.selected_project_id.is_empty() {
                    if let Some(first) = self.projects.first() {
                        let pid = first.id.clone();
                        self.selected_project_id = pid.clone();
                        self.send_bg(BgRequest::LoadSoulrig {
                            origin: origin.to_owned(),
                            project_id: pid,
                        });
                    }
                }
            }
            BgReply::ProjectsLoaded(Err(err)) => {
                self.set_banner(BannerTone::Warn, format!("未能读取灵动工坊工程列表：{err}"));
            }
            BgReply::PluginsLoaded(Ok((dir, list))) => {
                self.plugins_dir = dir;
                self.plugins = list;
                self.plugins_loaded = true;
                self.sync_default_industrial_v3_from_plugins();
            }
            BgReply::PluginsLoaded(Err(err)) => {
                self.set_banner(BannerTone::Warn, format!("未能读取热加载插件列表：{err}"));
            }
            BgReply::PluginsReloaded(Ok((report, list))) => {
                self.plugins = list;
                self.plugins_loaded = true;
                self.sync_default_industrial_v3_from_plugins();
                let summary = format!(
                    "热重载完成：新增 {} / 更新 {} / 移除 {} / 共 {} 个插件{}",
                    report.added.len(),
                    report.updated.len(),
                    report.removed.len(),
                    report.total_loaded,
                    if report.errors.is_empty() {
                        String::new()
                    } else {
                        format!("（{} 项加载警告）", report.errors.len())
                    }
                );
                self.last_reload_summary = summary.clone();
                self.set_banner(
                    if report.errors.is_empty() {
                        BannerTone::Ok
                    } else {
                        BannerTone::Warn
                    },
                    summary,
                );
            }
            BgReply::PluginsReloaded(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("插件热重载失败：{err}"));
            }
            BgReply::PluginToggled(Ok(updated)) => {
                if let Some(slot) = self.plugins.iter_mut().find(|p| p.id == updated.id) {
                    *slot = updated.clone();
                }
                if !updated.enabled && self.selected_decomposer_plugin_id == updated.id {
                    self.selected_decomposer_plugin_id.clear();
                }
                if !updated.enabled
                    && !self.decompose_mode_user_locked
                    && ((is_industrial_v4_plugin(&updated)
                        && self.decompose_mode == DecomposeModeChoice::IndustrialV4
                        && !self.plugins.iter().any(|p| p.enabled && is_industrial_v4_plugin(p)))
                        || (is_industrial_v3_plugin(&updated)
                            && self.decompose_mode == DecomposeModeChoice::IndustrialV3
                            && !self.plugins.iter().any(|p| p.enabled && is_industrial_v3_plugin(p))))
                {
                    // 禁用工业云端插件后安全回退至纯本地免费模式，绝不静默切换至其它云端模式
                    self.decompose_mode = DecomposeModeChoice::LocalFast;
                }
                self.sync_default_industrial_v3_from_plugins();
                self.set_banner(
                    BannerTone::Ok,
                    format!(
                        "插件「{}」已{}",
                        updated.name,
                        if updated.enabled { "启用" } else { "禁用" }
                    ),
                );
            }
            BgReply::PluginToggled(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("切换插件状态失败：{err}"));
            }
            BgReply::ProjectCreated { label, result } => match result {
                Ok(detail) => {
                    let pid = detail.id.clone();
                    self.selected_project_id = pid.clone();
                    self.set_banner(
                        BannerTone::Ok,
                        format!(
                            "{label}成功：「{}」（{} 图层 / {} 网格 / {} 物理组），正在载入 60fps 舞台…",
                            detail.name,
                            detail.stats.layer_count,
                            detail.stats.mesh_count,
                            detail.stats.physics_count
                        ),
                    );
                    self.send_bg(BgRequest::ListProjects {
                        origin: origin.to_owned(),
                    });
                    self.send_bg(BgRequest::LoadSoulrig {
                        origin: origin.to_owned(),
                        project_id: pid,
                    });
                }
                Err(err) => {
                    self.set_banner(BannerTone::Err, format!("{label}失败：{err}"));
                }
            },
            BgReply::DecomposeCompleted { project, report } => {
                self.decompose_in_flight = false;
                let pid = project.id.clone();
                let layer_count = if report.layer_count > 0 {
                    report.layer_count
                } else {
                    project.stats.layer_count.max(project.layers.len())
                };
                let summary = RigProjectSummaryDto {
                    id: project.id.clone(),
                    name: project.name.clone(),
                    canvas_width: if project.canvas_width > 0 {
                        project.canvas_width
                    } else {
                        report.width
                    },
                    canvas_height: if project.canvas_height > 0 {
                        project.canvas_height
                    } else {
                        report.height
                    },
                    layer_count,
                    mesh_count: project.stats.mesh_count,
                    deformer_count: project.stats.deformer_count,
                    physics_count: project.stats.physics_count,
                    preset_id: project.preset_id.clone(),
                    updated_at: project.updated_at.clone(),
                };
                if let Some(slot) = self.projects.iter_mut().find(|p| p.id == summary.id) {
                    *slot = summary;
                } else {
                    self.projects.insert(0, summary);
                }
                self.selected_project_id = pid.clone();
                self.recent_decompose_warn_project = if report.warnings.is_empty() {
                    None
                } else {
                    Some((pid.clone(), report.warnings.len()))
                };
                let warn_suffix = if report.warnings.is_empty() {
                    String::new()
                } else {
                    format!("，含 {} 条提示", report.warnings.len())
                };
                let banner_tone = if report.warnings.is_empty() {
                    BannerTone::Ok
                } else {
                    BannerTone::Warn
                };
                let banner_msg = format!(
                    "单图拆层完成：「{}」（{} 层 · {}x{} · {} · 云端命中 {}/回退 {}{}），正在载入 60fps 舞台…",
                    project.name,
                    layer_count,
                    report.width,
                    report.height,
                    decompose_mode_label(&report.mode),
                    report.cloud_hits,
                    report.cloud_fallbacks,
                    warn_suffix
                );
                self.last_decompose_report = Some(report);
                self.decompose_report_expanded = true;
                self.set_banner(banner_tone, banner_msg);
                self.send_bg(BgRequest::ListProjects {
                    origin: origin.to_owned(),
                });
                self.send_bg(BgRequest::LoadSoulrig {
                    origin: origin.to_owned(),
                    project_id: pid,
                });
            }
            BgReply::DecomposeFailed(err) => {
                self.decompose_in_flight = false;
                self.set_banner(BannerTone::Err, format!("单图一键拆层失败：{err}"));
            }
            BgReply::SoulrigLoaded { project_id, result } => {
                if project_id != self.selected_project_id {
                    return;
                }
                let decompose_warn_count = match &self.recent_decompose_warn_project {
                    Some((warn_pid, count)) if warn_pid == &project_id => {
                        let c = *count;
                        self.recent_decompose_warn_project = None;
                        Some(c)
                    }
                    _ => None,
                };
                match result {
                    Ok(doc) => {
                        let name = doc.name.clone();
                        let meshes = doc.meshes.len();
                        let defs = doc.deformers.len();
                        let phys = doc.physics_groups.len();
                        self.install_document(doc);
                        if let Some(warn_count) = decompose_warn_count {
                            self.set_banner(
                                BannerTone::Warn,
                                format!(
                                    "已载入「{name}」（{meshes} 网格 · {defs} Deformer · {phys} 物理组）（含 {warn_count} 条拆层降级提示，见左侧拆层报告）。"
                                ),
                            );
                        } else {
                            self.set_banner(
                                BannerTone::Ok,
                                format!("已载入「{name}」（{meshes} 网格 · {defs} Deformer · {phys} 物理组），移动鼠标体验追视与物理摆动。"),
                            );
                        }
                    }
                    Err(err) => {
                        self.set_banner(
                            BannerTone::Err,
                            format!("载入工程 {project_id} 的 .soulrig 模型失败：{err}"),
                        );
                    }
                }
            }
            BgReply::AutoRigFinished { project_id, result } => match result {
                Ok(detail) => {
                    self.semantic_dirty_layers = 0;
                    self.set_banner(
                        BannerTone::Ok,
                        format!(
                            "已重新自动绑定「{}」（{} 顶点 / {} 三角形），正在刷新舞台…",
                            detail.name, detail.stats.vertex_count, detail.stats.triangle_count
                        ),
                    );
                    self.send_bg(BgRequest::ListProjects {
                        origin: origin.to_owned(),
                    });
                    self.send_bg(BgRequest::LoadSoulrig {
                        origin: origin.to_owned(),
                        project_id,
                    });
                }
                Err(err) => {
                    self.set_banner(BannerTone::Err, format!("重新自动绑定失败：{err}"));
                }
            },
            BgReply::LayerUpdated(Ok(detail)) => {
                self.set_banner(
                    BannerTone::Ok,
                    format!("图层语义与显示设置已同步至工程「{}」。", detail.name),
                );
            }
            BgReply::LayerUpdated(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("保存图层修改失败：{err}"));
            }
            BgReply::ParametersSaved(Ok(detail)) => {
                self.set_banner(
                    BannerTone::Ok,
                    format!("当前默认参数已保存到工程「{}」。", detail.name),
                );
            }
            BgReply::ParametersSaved(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("保存参数失败：{err}"));
            }
            BgReply::PhysicsSaved(Ok(detail)) => {
                self.set_banner(
                    BannerTone::Ok,
                    format!("物理参数已保存到工程「{}」。", detail.name),
                );
            }
            BgReply::PhysicsSaved(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("保存物理设置失败：{err}"));
            }
            BgReply::FileExported { kind, dest, result } => match result {
                Ok(bytes) => {
                    let msg = format!(
                        "已导出 {kind}（{}）-> {}",
                        format_bytes(bytes),
                        dest.display()
                    );
                    self.last_export_summary = msg.clone();
                    self.set_banner(BannerTone::Ok, msg);
                }
                Err(err) => {
                    self.set_banner(BannerTone::Err, format!("导出 {kind} 失败：{err}"));
                }
            },
            BgReply::GifExported(Ok(info)) => {
                let gallery_part = match (&info.asset_id, &info.gallery_note) {
                    (Some(aid), _) => format!("，已收录作品图库（资产 {}）", truncate_id(aid, 10)),
                    (None, Some(note)) => format!("（{note}）"),
                    _ => String::new(),
                };
                let msg = format!(
                    "已渲染循环动画 GIF（{}x{}, {} 帧, {}）-> {}{}",
                    info.width,
                    info.height,
                    info.frames,
                    format_bytes(info.byte_len),
                    info.saved_path,
                    gallery_part
                );
                self.last_export_summary = msg.clone();
                self.set_banner(BannerTone::Ok, msg);
            }
            BgReply::GifExported(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("渲染循环动画 GIF 失败：{err}"));
            }
            BgReply::PluginExported(Ok(outcome)) => {
                let msg = format!(
                    "插件「{}」导出成功（{}）-> {}",
                    outcome.plugin_id,
                    format_bytes(outcome.bytes_written),
                    outcome.output_path
                );
                self.last_export_summary = msg.clone();
                self.set_banner(BannerTone::Ok, msg);
            }
            BgReply::PluginExported(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("导出器插件执行失败：{err}"));
            }
            BgReply::MicroRigBuilt(Ok((project, receipt))) => {
                let pid = project.id.clone();
                let summary = RigProjectSummaryDto {
                    id: project.id.clone(),
                    name: project.name.clone(),
                    canvas_width: project.canvas_width.max(1),
                    canvas_height: project.canvas_height.max(1),
                    layer_count: receipt.layer_count.max(project.stats.layer_count),
                    mesh_count: project.stats.mesh_count,
                    deformer_count: project.stats.deformer_count,
                    physics_count: project.stats.physics_count,
                    preset_id: project.preset_id.clone(),
                    updated_at: project.updated_at.clone(),
                };
                if let Some(slot) = self.projects.iter_mut().find(|p| p.id == summary.id) {
                    *slot = summary;
                } else {
                    self.projects.insert(0, summary);
                }
                self.selected_project_id = pid.clone();
                let gate_tone = if receipt.qc.passed_gate {
                    BannerTone::Ok
                } else {
                    BannerTone::Warn
                };
                let msg = format!(
                    "精品微动构建完成：「{}」（{} 层 · 静态重拼 PSNR {:.2} dB [门禁 >= {:.1} dB] · #080B12 亮边比 {:.2}% -> {:.2}%）-> {}",
                    project.name,
                    receipt.layer_count,
                    receipt.qc.psnr_db,
                    receipt.qc.psnr_gate_db,
                    receipt.qc.raw_bright_fringe_ratio * 100.0,
                    receipt.qc.bright_fringe_ratio * 100.0,
                    receipt.bundle_dir
                );
                self.last_export_summary = format!("已生成 .microrig -> {}", receipt.bundle_dir);
                self.last_microrig_receipt = Some(receipt);
                self.set_banner(gate_tone, msg);
                self.send_bg(BgRequest::ListProjects {
                    origin: origin.to_owned(),
                });
                self.send_bg(BgRequest::LoadSoulrig {
                    origin: origin.to_owned(),
                    project_id: pid,
                });
            }
            BgReply::MicroRigBuilt(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("构建精品微动立绘失败：{err}"));
            }
            BgReply::MicroRigExported(Ok(receipt)) => {
                let msg = format!(
                    "已导出 .microrig（{} 层 · PSNR {:.2} dB · #080B12 亮边比 {:.2}%）-> {}",
                    receipt.layer_count,
                    receipt.qc.psnr_db,
                    receipt.qc.bright_fringe_ratio * 100.0,
                    receipt.bundle_dir
                );
                self.last_export_summary = msg.clone();
                let tone = if receipt.qc.passed_gate {
                    BannerTone::Ok
                } else {
                    BannerTone::Warn
                };
                self.last_microrig_receipt = Some(receipt);
                self.set_banner(tone, msg);
            }
            BgReply::MicroRigExported(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("导出 .microrig 失败：{err}"));
            }
            BgReply::AvLoopI2vSubmitted(Ok(job_id)) => {
                self.set_banner(
                    BannerTone::Ok,
                    format!(
                        "首尾帧锁死 (first_frame = last_frame) 循环视频 I2V 任务已提交：Job {job_id}（完成后可在图库下载视频并一键打包 .avloop）"
                    ),
                );
            }
            BgReply::AvLoopI2vSubmitted(Err(err)) => {
                self.set_banner(
                    BannerTone::Err,
                    format!("提交首尾帧锁死循环视频 I2V 任务失败：{err}"),
                );
            }
            BgReply::AvLoopPacked(Ok((pack, push_opt))) => {
                let push_note = match &push_opt {
                    Some(push) => format!("，并已同步至 AgentSoul 舞台 {}", push.target_bundle_dir),
                    None => String::new(),
                };
                let msg = format!(
                    "双通道 Packed H.264/MP4 (.avloop) 打包成功：{}x{} + {}px Guard Band => {}x{} ({}){push_note}",
                    pack.manifest.logical_width,
                    pack.manifest.logical_height,
                    pack.manifest.guard_band_px,
                    pack.manifest.packed_width,
                    pack.manifest.packed_height,
                    format_bytes(pack.video_bytes),
                );
                self.last_export_summary = format!("已打包 .avloop -> {}", pack.bundle_dir);
                self.last_avloop_pack = Some(pack);
                if let Some(p) = push_opt {
                    self.last_avloop_push = Some(p);
                }
                self.set_banner(BannerTone::Ok, msg);
            }
            BgReply::AvLoopPacked(Err(err)) => {
                self.set_banner(BannerTone::Err, format!("打包双通道 .avloop 失败：{err}"));
            }
            BgReply::AvLoopStagePushed(Ok(push)) => {
                let msg = format!(
                    "已推送 .avloop 至 AgentSoul 舞台目录：{}（共 {}）",
                    push.target_bundle_dir,
                    format_bytes(push.total_bytes)
                );
                self.last_export_summary = msg.clone();
                self.last_avloop_push = Some(push);
                self.set_banner(BannerTone::Ok, msg);
            }
            BgReply::AvLoopStagePushed(Err(err)) => {
                self.set_banner(
                    BannerTone::Err,
                    format!("推送至 AgentSoul 舞台目录失败：{err}"),
                );
            }
            BgReply::TtsAudioReady(_) => {}
        }
    }

    // ────────────────────────── 主页面入口 ──────────────────────────

    /// 在本帧生成 OpenGL `PaintCallback` 之前（上一帧回调已释放，`Arc::strong_count == 1`），
    /// 零拷贝原地将右栏待应用的物理滑块修改写入 `SoulRigDocument`。
    fn apply_pending_physics_edit(&mut self) {
        let Some(edit) = self.pending_physics_edit.take() else {
            return;
        };
        let Some(doc_arc) = self.active_doc.as_mut() else {
            return;
        };
        let doc_mut = Arc::make_mut(doc_arc);
        for g in &mut doc_mut.physics_groups {
            if let Some(ref gid) = edit.group_id {
                if &g.id != gid {
                    continue;
                }
            }
            g.wind[0] = edit.wind;
            g.gravity[1] = edit.gravity;
            g.damping = edit.damping;
            let start = g.particles.len().min(1);
            let movable = &mut g.particles[start..];
            if !movable.is_empty() {
                let avg: f32 =
                    movable.iter().map(|p| p.acceleration).sum::<f32>() / movable.len() as f32;
                let ratio = if avg > 1e-4 { edit.stiffness / avg } else { edit.stiffness };
                for p in movable.iter_mut() {
                    p.acceleration = (p.acceleration * ratio).clamp(0.2, 4.0);
                }
            }
        }
    }

    fn sync_default_industrial_v3_from_plugins(&mut self) {
        if !self.selected_decomposer_plugin_id.is_empty()
            && !self
                .plugins
                .iter()
                .any(|p| p.id == self.selected_decomposer_plugin_id && p.enabled)
        {
            self.selected_decomposer_plugin_id.clear();
        }
        let enabled_v4 = self
            .plugins
            .iter()
            .find(|p| p.enabled && is_industrial_v4_plugin(p))
            .map(|p| (p.id.clone(), p.name.clone()));
        let enabled_v3 = self
            .plugins
            .iter()
            .find(|p| p.enabled && is_industrial_v3_plugin(p))
            .map(|p| (p.id.clone(), p.name.clone()));

        // 仅记录已启用的高级拆层插件可用状态供提示，绝不在用户未主动切换前静默升级为云端模式。
        self.available_industrial_plugin_hint = match (&enabled_v4, &enabled_v3) {
            (Some((_, name)), _) => Some(name.clone()),
            (None, Some((_, name))) => Some(name.clone()),
            (None, None) => None,
        };

        // 仅当用户当前已处于对应工业拆层模式时自动补全其插件 ID；
        // 若所选工业插件均已失效且未锁定，安全回退至纯本地免费的 LocalFast。
        match self.decompose_mode {
            DecomposeModeChoice::IndustrialV4 => {
                if let Some((v4_id, _)) = enabled_v4 {
                    if self.selected_decomposer_plugin_id.is_empty() {
                        self.selected_decomposer_plugin_id = v4_id;
                    }
                } else if !self.decompose_mode_user_locked {
                    self.decompose_mode = DecomposeModeChoice::LocalFast;
                }
            }
            DecomposeModeChoice::IndustrialV3 => {
                if let Some((v3_id, _)) = enabled_v3 {
                    if self.selected_decomposer_plugin_id.is_empty() {
                        self.selected_decomposer_plugin_id = v3_id;
                    }
                } else if !self.decompose_mode_user_locked {
                    self.decompose_mode = DecomposeModeChoice::LocalFast;
                }
            }
            DecomposeModeChoice::TurnaroundV5
            | DecomposeModeChoice::LocalFast
            | DecomposeModeChoice::HybridCloud => {}
        }
    }

    fn select_decompose_mode(&mut self, mode: DecomposeModeChoice) {
        self.decompose_mode = mode;
        self.decompose_mode_user_locked = true;
        match mode {
            DecomposeModeChoice::IndustrialV4 => {
                if let Some(v4) = self
                    .plugins
                    .iter()
                    .find(|p| p.enabled && is_industrial_v4_plugin(p))
                {
                    self.selected_decomposer_plugin_id = v4.id.clone();
                } else if let Some(v3) = self
                    .plugins
                    .iter()
                    .find(|p| p.enabled && is_industrial_v3_plugin(p))
                {
                    self.selected_decomposer_plugin_id = v3.id.clone();
                }
            }
            DecomposeModeChoice::IndustrialV3 => {
                if let Some(v3) = self
                    .plugins
                    .iter()
                    .find(|p| p.enabled && is_industrial_v3_plugin(p))
                {
                    self.selected_decomposer_plugin_id = v3.id.clone();
                } else if !self.selected_decomposer_plugin_id.is_empty()
                    && self.plugins.iter().any(|p| {
                        p.id == self.selected_decomposer_plugin_id && is_industrial_v4_plugin(p)
                    })
                {
                    self.selected_decomposer_plugin_id.clear();
                }
            }
            DecomposeModeChoice::TurnaroundV5
            | DecomposeModeChoice::HybridCloud
            | DecomposeModeChoice::LocalFast => {
                if !self.selected_decomposer_plugin_id.is_empty() {
                    let selected_is_ind = self.selected_decomposer_plugin_id
                        == "seethrough-industrial-v3"
                        || self.selected_decomposer_plugin_id == "soulrig-industrial-v4"
                        || self.plugins.iter().any(|p| {
                            p.id == self.selected_decomposer_plugin_id
                                && (is_industrial_v3_plugin(p) || is_industrial_v4_plugin(p))
                        });
                    if selected_is_ind {
                        self.selected_decomposer_plugin_id.clear();
                    }
                }
            }
        }
    }

    fn select_decompose_profile_auto(&mut self) {
        self.selected_profile_id.clear();
        self.decompose_model.clear();
    }

    fn resolve_decompose_target_max_dim(&self) -> u32 {
        let matched_plugin = if !self.selected_decomposer_plugin_id.is_empty() {
            self.plugins
                .iter()
                .find(|p| p.id == self.selected_decomposer_plugin_id && p.enabled)
        } else if self.decompose_mode == DecomposeModeChoice::IndustrialV4 {
            self.plugins
                .iter()
                .find(|p| p.enabled && is_industrial_v4_plugin(p))
                .or_else(|| {
                    self.plugins
                        .iter()
                        .find(|p| p.enabled && is_industrial_v3_plugin(p))
                })
        } else if self.decompose_mode == DecomposeModeChoice::IndustrialV3 {
            self.plugins
                .iter()
                .find(|p| p.enabled && is_industrial_v3_plugin(p))
        } else {
            None
        };
        if let Some(dim) = matched_plugin.and_then(|p| {
            p.config
                .get("max_dim")
                .or_else(|| p.config.get("default_max_dim"))
                .and_then(|v| v.as_u64())
        }) {
            return (dim as u32).clamp(256, 2048);
        }
        match self.decompose_mode {
            DecomposeModeChoice::TurnaroundV5 => 1280,
            DecomposeModeChoice::IndustrialV4 | DecomposeModeChoice::IndustrialV3 => {
                INDUSTRIAL_V3_DEFAULT_TARGET_MAX_DIM
            }
            DecomposeModeChoice::HybridCloud | DecomposeModeChoice::LocalFast => {
                DEFAULT_DECOMPOSE_TARGET_MAX_DIM
            }
        }
    }

    pub fn draw(
        &mut self,
        ui: &mut egui::Ui,
        origin: &str,
        audio_engine: &NativeAudioEngine,
        profiles: &[Profile],
    ) {
        self.apply_pending_physics_edit();
        self.handle_file_drop(ui.ctx(), origin);
        self.draw_toolbar(ui, origin, profiles);
        ui.add_space(theme::space::S);
        self.draw_status_strip(ui);
        ui.add_space(theme::space::S);

        let total_w = ui.available_width().max(860.0);
        let gap = 10.0_f32;
        let left_w = 276.0_f32.min(total_w * 0.27).max(230.0);
        let right_w = 286.0_f32.min(total_w * 0.28).max(240.0);
        let center_w = (total_w - left_w - right_w - gap * 2.0).max(320.0);
        let body_h = ui.available_height().clamp(340.0, 920.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;

            // 左栏：图层语义清单（含单图拆层质量报告折叠区）+ 热加载插件平台
            ui.allocate_ui_with_layout(
                vec2(left_w, body_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(left_w);
                    self.draw_left_column(ui, origin, left_w, body_h);
                },
            );

            // 中栏：60fps OpenGL 交互舞台 + 调试条 + 语音口型联调条
            ui.allocate_ui_with_layout(
                vec2(center_w, body_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(center_w);
                    self.draw_center_stage(ui, origin, audio_engine, center_w, body_h);
                },
            );

            // 右栏：快捷表情 + Cubism 参数滑块 + 物理微调 + 一键工业导出
            ui.allocate_ui_with_layout(
                vec2(right_w, body_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(right_w);
                    self.draw_right_column(ui, origin, right_w, body_h);
                },
            );
        });

        self.draw_cloud_consent_dialog(ui.ctx());
    }

    fn handle_file_drop(&mut self, ctx: &egui::Context, origin: &str) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            if let Some(path) = file.path {
                let is_psd = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("psd"));
                let is_img = is_supported_decompose_image_path(&path);
                if is_psd || is_img {
                    if self.decompose_in_flight {
                        self.set_banner(
                            BannerTone::Warn,
                            "当前正在拆层，请等待本次完成后再拖入新文件。",
                        );
                        break;
                    }
                    if is_psd {
                        self.workstation = RigWorkstation::PsdDraftAccelerator;
                        self.submit_psd_file(origin, &path);
                    } else if self.workstation == RigWorkstation::MicroMotion {
                        self.submit_microrig_image(Some(ctx), origin, &path);
                    } else {
                        self.submit_decompose_image(Some(ctx), origin, &path);
                    }
                    break;
                } else {
                    self.set_banner(
                        BannerTone::Warn,
                        format!(
                            "仅支持拖放标准分层 .psd 或单图立绘（.png / .jpg / .jpeg / .webp），已忽略 {}。",
                            path.file_name().and_then(|n| n.to_str()).unwrap_or("未知文件")
                        ),
                    );
                }
            }
        }
    }

    fn submit_psd_file(&mut self, origin: &str, path: &Path) {
        if self.decompose_in_flight {
            self.set_banner(
                BannerTone::Warn,
                "当前正在拆层，请等待本次完成后再导入 PSD。",
            );
            return;
        }
        if path.as_os_str().is_empty() {
            self.set_banner(BannerTone::Err, "所选 PSD 文件路径为空，无法导入。");
            return;
        }
        let is_psd = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("psd"));
        if !is_psd {
            self.set_banner(BannerTone::Err, "仅支持导入标准分层 .psd 文件。");
            return;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("导入 PSD 角色")
            .to_owned();
        self.set_banner(
            BannerTone::Info,
            format!("正在后台读取并自动绑定 PSD「{name}」…"),
        );
        self.send_bg(BgRequest::ImportPsd {
            origin: origin.to_owned(),
            name,
            path: path.to_path_buf(),
        });
    }

    fn submit_decompose_image(&mut self, ctx: Option<&egui::Context>, origin: &str, path: &Path) {
        if self.decompose_in_flight {
            self.set_banner(
                BannerTone::Warn,
                "当前正在拆层，请等待本次完成后再拖入新文件。",
            );
            return;
        }
        if path.as_os_str().is_empty() {
            self.set_banner(BannerTone::Err, "所选图片路径为空，无法执行单图拆层。");
            return;
        }
        if !is_supported_decompose_image_path(path) {
            self.set_banner(
                BannerTone::Err,
                "单图一键拆层仅支持 PNG / JPG / JPEG / WebP 图片文件。",
            );
            return;
        }
        let mode = self.decompose_mode;
        let target_max_dim = self.resolve_decompose_target_max_dim();
        let profile_id_opt = {
            let trimmed = self.selected_profile_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        let model_opt = {
            let trimmed = self.decompose_model.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        let plugin_id_opt = {
            let trimmed = self.selected_decomposer_plugin_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };

        // 云端拆层模式（HybridCloud / IndustrialV3 / IndustrialV4）在未获本会话同意前必须弹出明确确认框，
        // 绝不静默上传本地图像或触发第三方云端 API 计费。
        if mode.uses_cloud() && !self.cloud_upload_session_approved {
            self.pending_cloud_action = Some(PendingCloudAction::DecomposeImage {
                origin: origin.to_owned(),
                path: path.to_path_buf(),
                mode,
                target_max_dim,
                profile_id: profile_id_opt,
                model: model_opt,
                plugin_id: plugin_id_opt,
            });
            self.cloud_consent_remember_checked = false;
            self.set_banner(
                BannerTone::Warn,
                format!(
                    "「{}」模式会将原图上传至已配置云端渠道并可能产生 API 费用，请在弹窗中确认后继续。",
                    mode.label()
                ),
            );
            if let Some(c) = ctx {
                c.request_repaint();
            }
            return;
        }

        self.execute_decompose_image_now(
            ctx,
            origin,
            path,
            mode,
            target_max_dim,
            profile_id_opt,
            model_opt,
            plugin_id_opt,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_decompose_image_now(
        &mut self,
        ctx: Option<&egui::Context>,
        origin: &str,
        path: &Path,
        mode: DecomposeModeChoice,
        target_max_dim: u32,
        profile_id_opt: Option<String>,
        model_opt: Option<String>,
        plugin_id_opt: Option<String>,
    ) {
        if self.decompose_in_flight {
            self.set_banner(
                BannerTone::Warn,
                "当前正在拆层，请等待本次完成后再发起新任务。",
            );
            return;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("单图拆层角色")
            .to_owned();
        let progress_msg = match mode {
            DecomposeModeChoice::TurnaroundV5 => {
                format!("正在执行三视图 V5 多视角融合与 60-90 层自动绑定「{name}」（纯本地侧面3D校准 + 背面纹理融合），请稍候…")
            }
            DecomposeModeChoice::IndustrialV4 => {
                format!("正在执行工业 v4 60-80 层拆件与自动绑定「{name}」（球形关节 + 6 套独立手势 + SAM），请稍候…")
            }
            DecomposeModeChoice::IndustrialV3 => {
                format!("正在执行工业 31 层 v3 拆件与自动绑定「{name}」（5 底板 + 本机 See-through SAM），请稍候…")
            }
            DecomposeModeChoice::HybridCloud => {
                format!("正在端云拆层与自动绑定「{name}」，请稍候…")
            }
            DecomposeModeChoice::LocalFast => {
                format!("正在纯本地极速拆层与自动绑定「{name}」，请稍候…")
            }
        };
        self.decompose_in_flight = true;
        self.set_banner(BannerTone::Info, progress_msg);

        let reply_tx = self.reply_tx.clone();
        let credentials = Arc::clone(&self.credential_provider);
        let origin_owned = origin.to_owned();
        let path_owned = path.to_path_buf();
        let mode_owned = mode.api_value().to_owned();
        let repaint_ctx = ctx.cloned();

        match thread::Builder::new()
            .name("studio-rig-decompose".to_owned())
            .spawn(move || {
                let reply = execute_decompose_image_request(
                    &credentials,
                    &origin_owned,
                    &name,
                    &path_owned,
                    &mode_owned,
                    target_max_dim,
                    profile_id_opt.as_deref(),
                    model_opt.as_deref(),
                    plugin_id_opt.as_deref(),
                );
                let _ = reply_tx.send(reply);
                if let Some(c) = repaint_ctx {
                    c.request_repaint();
                }
            }) {
            Ok(_) => {
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
            Err(err) => {
                self.decompose_in_flight = false;
                self.set_banner(
                    BannerTone::Err,
                    format!("启动单图拆层后台线程失败：{err}"),
                );
            }
        }
    }

    fn request_avloop_i2v(
        &mut self,
        ctx: Option<&egui::Context>,
        origin: &str,
        profiles: &[Profile],
    ) {
        let pid = if self.selected_profile_id.trim().is_empty() {
            profiles
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_else(|| "default".to_owned())
        } else {
            self.selected_profile_id.trim().to_owned()
        };
        let model_opt = {
            let m = self.decompose_model.trim();
            (!m.is_empty()).then(|| m.to_owned())
        };
        let prompt = self.avloop_loop_prompt.clone();
        let frame_job_id = self.avloop_frame_job_id.trim().to_owned();
        let frame_asset_id = self.avloop_frame_asset_id.trim().to_owned();
        let duration_seconds = self.avloop_duration_secs.max(3);
        let fps = self.avloop_fps;

        if !self.cloud_upload_session_approved {
            self.pending_cloud_action = Some(PendingCloudAction::AvLoopSubmitI2v {
                origin: origin.to_owned(),
                profile_id: pid,
                model: model_opt,
                prompt,
                frame_job_id,
                frame_asset_id,
                duration_seconds,
                fps,
            });
            self.cloud_consent_remember_checked = false;
            self.set_banner(
                BannerTone::Warn,
                "首尾帧锁死 I2V 将把锚点图像发送至已配置云端视频渠道并可能产生 API 费用，请在弹窗中确认后继续。",
            );
            if let Some(c) = ctx {
                c.request_repaint();
            }
            return;
        }

        self.execute_avloop_i2v_now(
            origin.to_owned(),
            pid,
            model_opt,
            prompt,
            frame_job_id,
            frame_asset_id,
            duration_seconds,
            fps,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_avloop_i2v_now(
        &mut self,
        origin: String,
        profile_id: String,
        model: Option<String>,
        prompt: String,
        frame_job_id: String,
        frame_asset_id: String,
        duration_seconds: u32,
        fps: u32,
    ) {
        self.set_banner(
            BannerTone::Info,
            "正在提交首尾帧锁死 (first_frame = last_frame) 循环视频 I2V 任务…",
        );
        self.send_bg(BgRequest::AvLoopSubmitI2v {
            origin,
            profile_id,
            model,
            prompt,
            frame_job_id,
            frame_asset_id,
            duration_seconds,
            fps,
        });
    }

    fn confirm_pending_cloud_action(&mut self, ctx: Option<&egui::Context>) -> bool {
        let Some(action) = self.pending_cloud_action.take() else {
            return false;
        };
        if self.cloud_consent_remember_checked {
            self.cloud_upload_session_approved = true;
        }
        self.cloud_consent_remember_checked = false;
        match action {
            PendingCloudAction::DecomposeImage {
                origin,
                path,
                mode,
                target_max_dim,
                profile_id,
                model,
                plugin_id,
            } => {
                self.execute_decompose_image_now(
                    ctx,
                    &origin,
                    &path,
                    mode,
                    target_max_dim,
                    profile_id,
                    model,
                    plugin_id,
                );
            }
            PendingCloudAction::AvLoopSubmitI2v {
                origin,
                profile_id,
                model,
                prompt,
                frame_job_id,
                frame_asset_id,
                duration_seconds,
                fps,
            } => {
                self.execute_avloop_i2v_now(
                    origin,
                    profile_id,
                    model,
                    prompt,
                    frame_job_id,
                    frame_asset_id,
                    duration_seconds,
                    fps,
                );
            }
        }
        true
    }

    fn cancel_pending_cloud_action(&mut self) {
        self.pending_cloud_action = None;
        self.cloud_consent_remember_checked = false;
        self.set_banner(
            BannerTone::Info,
            "已取消云端上传操作，未发送任何图像数据或 API 计费请求。",
        );
    }

    fn draw_cloud_consent_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_cloud_action.clone() else {
            return;
        };
        let mut action_confirm = false;
        let mut action_cancel = false;

        let (op_title, target_desc, channel_desc) = match &pending {
            PendingCloudAction::DecomposeImage {
                path,
                mode,
                profile_id,
                model,
                plugin_id,
                ..
            } => {
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("所选图片");
                let ch = profile_id
                    .as_deref()
                    .unwrap_or("自动首选（已配置支持图像编辑的云端渠道）");
                let mdl = model.as_deref().unwrap_or("渠道默认编辑模型");
                let plg = plugin_id
                    .as_deref()
                    .map(|p| format!(" · 插件 {p}"))
                    .unwrap_or_default();
                (
                    format!("单图云端拆层（{}）", mode.label()),
                    format!("待上传图像：{file_name}"),
                    format!("目标渠道：{ch} · 模型：{mdl}{plg}"),
                )
            }
            PendingCloudAction::AvLoopSubmitI2v {
                profile_id,
                model,
                frame_job_id,
                frame_asset_id,
                duration_seconds,
                fps,
                ..
            } => {
                let mdl = model.as_deref().unwrap_or("渠道默认视频模型");
                (
                    "工位 ② 首尾帧锁死云端图生视频 (I2V)".to_owned(),
                    format!("图库锚点：{frame_job_id} / {frame_asset_id}（{duration_seconds}s @ {fps}fps）"),
                    format!("目标渠道：{profile_id} · 模型：{mdl}"),
                )
            }
        };

        egui::Window::new("云端图像上传与 API 费用确认")
            .id(egui::Id::new("rig_cloud_upload_consent_modal"))
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .collapsible(false)
            .resizable(false)
            .default_width(448.0)
            .min_width(448.0)
            .max_width(448.0)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(Color32::from_rgba_unmultiplied(18, 22, 38, 248))
                    .stroke(Stroke::new(1.4_f32, theme::WARN))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(format!("即将执行：{op_title}"))
                        .size(13.5)
                        .strong()
                        .color(theme::WARN),
                );
                ui.label(
                    RichText::new(
                        "该操作会将您的图像发送至已配置的第三方云端渠道进行处理，并可能按对应服务商费率产生 API 调用费用。未点击「确认并继续」前不会上传任何数据。",
                    )
                    .size(11.5)
                    .color(theme::INK),
                );

                egui::Frame::new()
                    .fill(theme::GLASS_LO)
                    .stroke(Stroke::new(1.0_f32, theme::EDGE))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&target_desc).size(11.0).color(theme::INK));
                        ui.label(RichText::new(&channel_desc).size(10.5).color(theme::DIM));
                    });

                ui.label(
                    RichText::new(
                        "提示：如需 100% 纯本地免费且不上传原图，请点击「取消」并选择「本地 (LocalFast)」模式或使用工位 ① 精品微动立绘。",
                    )
                    .size(10.5)
                    .color(theme::FAINT),
                );

                ui.checkbox(
                    &mut self.cloud_consent_remember_checked,
                    RichText::new("本次会话不再提醒（关闭桌面端后自动重置）")
                        .size(11.0)
                        .color(theme::DIM),
                );

                ui.separator();
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if theme::primary_button(ui, "确认并继续", true, vec2(116.0, 28.0)).clicked()
                        {
                            action_confirm = true;
                        }
                        if theme::pill_button(ui, "取消", false, vec2(84.0, 28.0)).clicked() {
                            action_cancel = true;
                        }
                    });
                });
            });

        if action_confirm {
            self.confirm_pending_cloud_action(Some(ctx));
        } else if action_cancel {
            self.cancel_pending_cloud_action();
        }
    }

    fn pick_and_submit_decompose_image(&mut self, ctx: &egui::Context, origin: &str) {
        if self.decompose_in_flight {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("角色立绘图片", &["png", "jpg", "jpeg", "webp"])
            .pick_file()
        {
            self.submit_decompose_image(Some(ctx), origin, &path);
        }
    }

    fn submit_microrig_image(&mut self, ctx: Option<&egui::Context>, origin: &str, path: &Path) {
        if self.decompose_in_flight {
            self.set_banner(
                BannerTone::Warn,
                "当前正在处理立绘，请等待本次完成后再发起新任务。",
            );
            return;
        }
        if !is_supported_decompose_image_path(path) {
            self.set_banner(
                BannerTone::Err,
                "精品微动构建仅支持 PNG / JPG / JPEG / WebP 立绘图片。",
            );
            return;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("精品微动立绘")
            .to_owned();
        self.decompose_in_flight = true;
        self.set_banner(
            BannerTone::Info,
            format!("正在构建 14 层保原画精品微动「{name}」（反混合去污染 + #080B12 验边 + PSNR>=38dB 质检）…"),
        );

        let reply_tx = self.reply_tx.clone();
        let credentials = Arc::clone(&self.credential_provider);
        let origin_owned = origin.to_owned();
        let path_owned = path.to_path_buf();
        let repaint_ctx = ctx.cloned();

        if let Err(err) = thread::Builder::new()
            .name("studio-rig-microrig".to_owned())
            .spawn(move || {
                let res = read_and_validate_image_for_decompose(&path_owned).and_then(|bytes| {
                    let client = Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(4))
                        .timeout(Duration::from_secs(120))
                        .build()
                        .map_err(|e| format!("初始化 HTTP 客户端失败：{e}"))?;
                    let b64 = encode_base64_standard(&bytes);
                    send_json_api_with_timeout(
                        &client,
                        &credentials,
                        &origin_owned,
                        Method::POST,
                        "/api/v1/rigs/microrig/build",
                        Some(json!({
                            "name": name,
                            "imageBase64": b64,
                            "decontaminateEdges": true,
                        })),
                        Some(Duration::from_secs(120)),
                    )
                    .and_then(parse_microrig_build_result)
                });
                let _ = reply_tx.send(BgReply::MicroRigBuilt(res));
                if let Some(c) = repaint_ctx {
                    c.request_repaint();
                }
            })
        {
            self.decompose_in_flight = false;
            self.set_banner(
                BannerTone::Err,
                format!("启动精品微动后台线程失败：{err}"),
            );
        }
    }

    fn pick_and_submit_microrig_image(&mut self, ctx: &egui::Context, origin: &str) {
        if self.decompose_in_flight {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("角色立绘原画", &["png", "jpg", "jpeg", "webp"])
            .pick_file()
        {
            self.submit_microrig_image(Some(ctx), origin, &path);
        }
    }

    fn draw_verify_backdrop_toggle(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(theme::GLASS_LO)
            .corner_radius(CornerRadius::same(8))
            .stroke(Stroke::new(1.0_f32, theme::EDGE))
            .inner_margin(Margin::symmetric(3, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let is_dark = self.stage_backdrop == StageBackdrop::ObsidianDark;
                    let dark_btn = egui::Button::new(
                        RichText::new("深黑底 #080B12")
                            .size(theme::text::MICRO)
                            .color(if is_dark { Color32::WHITE } else { theme::FAINT }),
                    )
                    .fill(if is_dark {
                        Color32::from_rgb(0x08, 0x0B, 0x12)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if is_dark {
                        Stroke::new(1.0_f32, RIG_MINT)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(6));
                    if ui
                        .add(dark_btn)
                        .on_hover_text("切换为 #080B12 深黑验边底：任何半透明残留白边立即无所遁形，杜绝白底掩盖白边自欺欺人")
                        .clicked()
                    {
                        self.stage_backdrop = StageBackdrop::ObsidianDark;
                    }

                    let is_xuan = self.stage_backdrop == StageBackdrop::XuanPaper;
                    let xuan_btn = egui::Button::new(
                        RichText::new("宣纸底 #F4F1EA")
                            .size(theme::text::MICRO)
                            .color(if is_xuan {
                                Color32::from_rgb(28, 30, 38)
                            } else {
                                theme::FAINT
                            }),
                    )
                    .fill(if is_xuan {
                        Color32::from_rgb(0xF4, 0xF1, 0xEA)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if is_xuan {
                        Stroke::new(1.0_f32, theme::ACCENT)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(6));
                    if ui
                        .add(xuan_btn)
                        .on_hover_text("切换为 #F4F1EA 温润宣纸底：检验浅色书房宣纸背景下的边缘融合度与黑边残留")
                        .clicked()
                    {
                        self.stage_backdrop = StageBackdrop::XuanPaper;
                    }
                });
            });
    }

    // ────────────────────────── 顶部工具栏 ──────────────────────────

    fn draw_toolbar(&mut self, ui: &mut egui::Ui, origin: &str, profiles: &[Profile]) {
        let mut pick_project: Option<String> = None;
        let mut trigger_refresh = false;
        let mut trigger_decompose = false;
        let mut trigger_microrig_build = false;
        let mut trigger_microrig_export = false;
        let mut trigger_demo = false;
        let mut trigger_import_psd = false;
        let mut trigger_autorig = false;
        let mut trigger_avloop_i2v = false;
        let mut trigger_avloop_pack_rig = false;
        let mut trigger_avloop_pack_video = false;
        let mut trigger_avloop_pack_seq = false;
        let mut trigger_avloop_push_stage = false;

        let active_stats = self.active_doc.as_ref().map(|doc| {
            let verts: usize = doc.meshes.iter().map(|m| m.positions.len()).sum();
            let tris: usize = doc.meshes.iter().map(|m| m.indices.len() / 3).sum();
            (verts, tris, doc.deformers.len(), doc.physics_groups.len())
        });
        let gl_failed = self.gl_init_error.lock().ok().is_some_and(|e| e.is_some());
        let gl_active = self.has_gl && !gl_failed;

        let toolbar_w = ui.available_width();
        let inner_w = (toolbar_w - 26.0).max(200.0);
        let selected_label = self
            .projects
            .iter()
            .find(|p| p.id == self.selected_project_id)
            .map(|p| p.name.clone())
            .or_else(|| self.active_doc.as_ref().map(|d| d.name.clone()))
            .unwrap_or_else(|| {
                if self.projects.is_empty() {
                    "暂无工程".to_owned()
                } else {
                    "选择绑定工程".to_owned()
                }
            });
        let can_decompose = !self.decompose_in_flight;
        let can_import_psd = !self.decompose_in_flight;
        let can_demo = self.in_flight_ops == 0;
        let can_autorig = self.active_doc.is_some() && self.in_flight_ops == 0;
        let decompose_in_flight = self.decompose_in_flight;
        let fps_ema = self.fps_ema;

        let decomposer_plugins: Vec<RigPluginItemDto> = self
            .plugins
            .iter()
            .filter(|p| p.kind == RigPluginKind::Decomposer)
            .cloned()
            .collect();
        let has_v4_plugin_enabled = decomposer_plugins
            .iter()
            .any(|p| p.enabled && is_industrial_v4_plugin(p));
        let has_v3_plugin_enabled = decomposer_plugins
            .iter()
            .any(|p| p.enabled && is_industrial_v3_plugin(p));

        let selected_profile_ref = profiles
            .iter()
            .find(|p| p.id == self.selected_profile_id);
        let model_candidates: Vec<String> = if let Some(prof) = selected_profile_ref {
            profile_available_edit_models(prof)
        } else {
            let mut merged = Vec::new();
            for prof in profiles.iter().filter(|p| profile_supports_cloud_edit(p)) {
                for m in profile_available_edit_models(prof) {
                    if !merged.iter().any(|x| x == &m) {
                        merged.push(m);
                    }
                }
            }
            if merged.is_empty() {
                merged.push("gpt-image-2.6-sunburst".to_owned());
            }
            merged
        };

        theme::glass_card()
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(inner_w);
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                // ── 顶栏第 0 行：Creative Studio v4.3 三大工位切换胶囊卡片 + 工程快选 + FPS ──
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for ws in RigWorkstation::ALL {
                        let active = self.workstation == ws;
                        let accent = match ws {
                            RigWorkstation::MicroMotion => RIG_MINT,
                            RigWorkstation::AlphaVideoStage => theme::ACCENT,
                            RigWorkstation::PsdDraftAccelerator => theme::LAVENDER,
                        };
                        let fill = if active {
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44)
                        } else {
                            theme::GLASS_LO
                        };
                        let btn = egui::Button::new(
                            RichText::new(ws.pill_title())
                                .size(theme::text::CAPTION)
                                .strong()
                                .color(if active { theme::INK } else { theme::DIM }),
                        )
                        .fill(fill)
                        .stroke(Stroke::new(
                            if active { 1.4_f32 } else { 1.0_f32 },
                            if active { accent } else { theme::EDGE },
                        ))
                        .corner_radius(CornerRadius::same(9))
                        .min_size(vec2(154.0, 28.0));
                        if ui.add(btn).on_hover_text(ws.hover_desc()).clicked() {
                            self.workstation = ws;
                        }
                    }

                    ui.separator();

                    egui::ComboBox::from_id_salt("rig_project_selector")
                        .width(138.0)
                        .selected_text(
                            RichText::new(&selected_label)
                                .size(theme::text::CAPTION)
                                .color(theme::INK),
                        )
                        .show_ui(ui, |ui| {
                            if self.projects.is_empty() {
                                ui.label(
                                    RichText::new("尚未创建灵动工程")
                                        .size(theme::text::MICRO)
                                        .color(theme::FAINT),
                                );
                            }
                            for proj in &self.projects {
                                let label = format!(
                                    "{} ({}层/{}物理)",
                                    proj.name, proj.layer_count, proj.physics_count
                                );
                                if ui
                                    .selectable_label(self.selected_project_id == proj.id, label)
                                    .clicked()
                                {
                                    pick_project = Some(proj.id.clone());
                                }
                            }
                        });

                    if theme::pill_button(ui, "刷新", false, vec2(44.0, 26.0)).clicked() {
                        trigger_refresh = true;
                    }

                    if ui
                        .add_enabled_ui(can_demo, |ui| {
                            theme::pill_button(ui, "演示角色", false, vec2(72.0, 26.0))
                        })
                        .inner
                        .on_hover_text("合成 16 层砚青标准演示角色")
                        .clicked()
                    {
                        trigger_demo = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let fps_text = format!(
                            "{} {:.0} FPS",
                            if gl_active { "GL" } else { "CPU" },
                            fps_ema.clamp(0.0, 240.0)
                        );
                        draw_badge(
                            ui,
                            &fps_text,
                            if gl_active { RIG_MINT } else { theme::WARN },
                        );
                        if let Some((verts, tris, defs, phys)) = active_stats {
                            draw_badge(ui, &format!("物理 {phys} · 形变 {defs} · {verts}v/{tris}t"), theme::DIM);
                        }
                    });
                });

                ui.separator();

                // ── 按当前选中工位渲染专属工作台控制栏 ──
                match self.workstation {
                    RigWorkstation::MicroMotion => {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if theme::primary_button(
                                ui,
                                if decompose_in_flight {
                                    "构建微动中…"
                                } else {
                                    "一键构建 14 层精品微动 (.microrig)"
                                },
                                can_decompose,
                                vec2(216.0, 28.0),
                            )
                            .on_hover_text("保原画零重绘糊脸：反混合去白边 + 14层平滑余弦羽化拆分 + 静态重拼 PSNR>=38.0dB 门禁")
                            .clicked()
                            {
                                trigger_microrig_build = true;
                            }

                            if ui
                                .add_enabled_ui(
                                    self.active_doc.is_some() && self.in_flight_ops == 0,
                                    |ui| theme::pill_button(ui, "导出 .microrig 包", false, vec2(118.0, 28.0)),
                                )
                                .inner
                                .clicked()
                            {
                                trigger_microrig_export = true;
                            }

                            if ui
                                .add_enabled_ui(can_autorig, |ui| {
                                    theme::pill_button(ui, "重新自动绑定", false, vec2(96.0, 28.0))
                                })
                                .inner
                                .clicked()
                            {
                                trigger_autorig = true;
                            }

                            ui.separator();
                            ui.label(RichText::new("验边底色").size(11.0).color(theme::DIM));
                            self.draw_verify_backdrop_toggle(ui);

                            if let Some(rec) = &self.last_microrig_receipt {
                                let psnr_ok = rec.qc.psnr_db >= rec.qc.psnr_gate_db.max(38.0);
                                draw_badge(
                                    ui,
                                    &format!(
                                        "PSNR {:.2} dB {}",
                                        rec.qc.psnr_db,
                                        if psnr_ok { ">=38dB 通过" } else { "<38dB 告警" }
                                    ),
                                    if psnr_ok { theme::OK } else { theme::WARN },
                                );
                                draw_badge(
                                    ui,
                                    &format!(
                                        "#080B12 亮边比 {:.2}%",
                                        rec.qc.bright_fringe_ratio * 100.0
                                    ),
                                    if rec.qc.bright_fringe_ratio <= 0.035 {
                                        RIG_MINT
                                    } else {
                                        theme::WARN
                                    },
                                );
                            } else {
                                ui.label(
                                    RichText::new("门禁标准：静态重拼 PSNR >= 38.0 dB · #080B12 深黑底严查白边")
                                        .size(10.5)
                                        .color(theme::FAINT),
                                );
                            }
                        });
                    }

                    RigWorkstation::AlphaVideoStage => {
                        // 第 1 行：首尾帧锁死 (first_frame = last_frame) 云端循环 I2V 提交
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            draw_tiny_tag(ui, "首尾帧锁死 first=last", theme::ACCENT);
                            ui.label(RichText::new("渠道").size(10.5).color(theme::DIM));
                            let prof_text = if self.selected_profile_id.is_empty() {
                                profiles
                                    .first()
                                    .map(|p| truncate_chars(&p.id, 14))
                                    .unwrap_or_else(|| "填写渠道".to_owned())
                            } else {
                                truncate_chars(&self.selected_profile_id, 14)
                            };
                            egui::ComboBox::from_id_salt("avloop_i2v_profile_combo")
                                .width(118.0)
                                .selected_text(RichText::new(prof_text).size(theme::text::MICRO).color(theme::INK))
                                .show_ui(ui, |ui| {
                                    for prof in profiles {
                                        if ui
                                            .selectable_label(
                                                self.selected_profile_id == prof.id,
                                                format!("{} ({})", prof.label, prof.id),
                                            )
                                            .clicked()
                                        {
                                            self.selected_profile_id = prof.id.clone();
                                        }
                                    }
                                });

                            ui.label(RichText::new("锚点 jobId").size(10.5).color(theme::DIM));
                            ui.add_sized(
                                vec2(108.0, 22.0),
                                egui::TextEdit::singleline(&mut self.avloop_frame_job_id)
                                    .hint_text("图库 jobId"),
                            );
                            ui.label(RichText::new("assetId").size(10.5).color(theme::DIM));
                            ui.add_sized(
                                vec2(108.0, 22.0),
                                egui::TextEdit::singleline(&mut self.avloop_frame_asset_id)
                                    .hint_text("图库 assetId"),
                            );
                            ui.add_sized(
                                vec2(180.0, 22.0),
                                egui::TextEdit::singleline(&mut self.avloop_loop_prompt)
                                    .hint_text("无缝循环微动提示词…"),
                            );

                            let can_i2v = self.in_flight_ops == 0
                                && !self.avloop_frame_job_id.trim().is_empty()
                                && !self.avloop_frame_asset_id.trim().is_empty();
                            if theme::pill_button(ui, "提交锁死首尾帧 I2V", can_i2v, vec2(132.0, 25.0))
                                .on_hover_text("强制 first_frame = last_frame 提交云端图生视频任务，保证循环首尾严丝合缝")
                                .clicked()
                                && can_i2v
                            {
                                trigger_avloop_i2v = true;
                            }
                        });

                        // 第 2 行：FFmpeg 双通道 Packed H.264/MP4（左 RGB + 8px Guard Band + 右全分辨率 Alpha）打包与推送
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            draw_tiny_tag(ui, "Packed H.264 · 8px Guard", RIG_MINT);

                            if theme::primary_button(
                                ui,
                                "当前舞台角色打包 .avloop",
                                self.active_doc.is_some() && self.in_flight_ops == 0,
                                vec2(162.0, 26.0),
                            )
                            .on_hover_text("将当前角色渲染为无缝呼吸循环并调用本机 FFmpeg (CREATE_NO_WINDOW) 编码双通道 loop.mp4 + poster.png + stage_loop.json")
                            .clicked()
                            {
                                trigger_avloop_pack_rig = true;
                            }

                            if ui
                                .add_enabled_ui(self.in_flight_ops == 0, |ui| {
                                    theme::pill_button(ui, "选视频打包 .avloop", false, vec2(126.0, 26.0))
                                })
                                .inner
                                .on_hover_text("选择去背视频或纯色底 I2V 视频转码为左 RGB + 8px Guard Band + 右全分辨率 Alpha 的 .avloop 包")
                                .clicked()
                            {
                                trigger_avloop_pack_video = true;
                            }

                            if ui
                                .add_enabled_ui(self.in_flight_ops == 0, |ui| {
                                    theme::pill_button(ui, "选透明PNG序列打包", false, vec2(126.0, 26.0))
                                })
                                .inner
                                .clicked()
                            {
                                trigger_avloop_pack_seq = true;
                            }

                            ui.checkbox(&mut self.avloop_auto_push_stage, "打包后直推舞台");

                            let has_packed = self.last_avloop_pack.is_some();
                            if ui
                                .add_enabled_ui(has_packed && self.in_flight_ops == 0, |ui| {
                                    theme::pill_button(
                                        ui,
                                        "一键推送至 AgentSoul 舞台",
                                        has_packed,
                                        vec2(164.0, 26.0),
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                trigger_avloop_push_stage = true;
                            }

                            if let Some(pk) = &self.last_avloop_pack {
                                draw_badge(
                                    ui,
                                    &format!(
                                        "{}x{} -> {}px ({})",
                                        pk.manifest.logical_width,
                                        pk.manifest.logical_height,
                                        pk.manifest.packed_width,
                                        pk.manifest.encoder
                                    ),
                                    RIG_MINT,
                                );
                            }
                        });
                    }

                    RigWorkstation::PsdDraftAccelerator => {
                        // 诚实重定位横幅（必现，绝不夸大未经精修的 80 层初稿）
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(88, 62, 22, 92))
                            .stroke(Stroke::new(1.0_f32, theme::WARN))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("初稿加速台定位：")
                                            .size(11.0)
                                            .strong()
                                            .color(theme::WARN),
                                    );
                                    ui.label(
                                        RichText::new(PSD_DRAFT_HONEST_BANNER)
                                            .size(11.0)
                                            .color(theme::INK),
                                    );
                                });
                            });

                        // 工业拆件模式 + 预拆 PSD 初稿 + 导入 PSD + 云端渠道与插件选择
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            egui::Frame::new()
                                .fill(theme::GLASS_LO)
                                .corner_radius(CornerRadius::same(10))
                                .stroke(Stroke::new(1.0_f32, theme::EDGE))
                                .inner_margin(Margin::symmetric(3, 2))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        for mode in DecomposeModeChoice::ALL {
                                            let active = self.decompose_mode == mode;
                                            let min_w = match mode {
                                                DecomposeModeChoice::TurnaroundV5 => 52.0,
                                                DecomposeModeChoice::IndustrialV4
                                                | DecomposeModeChoice::IndustrialV3 => 42.0,
                                                _ => 34.0,
                                            };
                                            let btn = egui::Button::new(
                                                RichText::new(mode.chip_label())
                                                    .size(theme::text::MICRO)
                                                    .color(if active { theme::INK } else { theme::FAINT }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(64, 108, 168, 220)
                                            } else {
                                                Color32::TRANSPARENT
                                            })
                                            .corner_radius(CornerRadius::same(7))
                                            .min_size(vec2(min_w, 22.0));
                                            if ui.add(btn).clicked() {
                                                self.select_decompose_mode(mode);
                                            }
                                        }
                                    });
                                });

                            if theme::primary_button(
                                ui,
                                if decompose_in_flight {
                                    "预拆初稿中…"
                                } else if self.decompose_mode == DecomposeModeChoice::TurnaroundV5 {
                                    "三视图 V5 (60-90层)"
                                } else {
                                    "单图预拆 PSD 初稿"
                                },
                                can_decompose,
                                vec2(126.0, 26.0),
                            )
                            .clicked()
                            {
                                trigger_decompose = true;
                            }

                            if ui
                                .add_enabled_ui(can_import_psd, |ui| {
                                    theme::pill_button(ui, "导入精修后 .psd", false, vec2(106.0, 26.0))
                                })
                                .inner
                                .clicked()
                                && can_import_psd
                            {
                                trigger_import_psd = true;
                            }

                            let cloud_active = self.decompose_mode.uses_cloud();
                            if !cloud_active {
                                let hint_text = if self.decompose_mode == DecomposeModeChoice::TurnaroundV5 {
                                    "三视图 V5 纯本地 · 自动切分正/侧/背并融合 60-90 层".to_owned()
                                } else {
                                    match &self.available_industrial_plugin_hint {
                                        Some(name) => {
                                            format!("纯本地免费 · 检测到可用高级插件「{name}」，可按需手动切换")
                                        }
                                        None => "纯本地免费 · 默认不上传原图".to_owned(),
                                    }
                                };
                                draw_tiny_tag(ui, &hint_text, RIG_MINT);
                            }
                            ui.label(
                                RichText::new("渠道")
                                    .size(10.5)
                                    .color(if cloud_active { theme::DIM } else { theme::FAINT }),
                            );
                            let prof_sel_text = if self.selected_profile_id.is_empty() {
                                "自动首选".to_owned()
                            } else if let Some(prof) = selected_profile_ref {
                                truncate_chars(&format_profile_option_label(prof), 16)
                            } else {
                                truncate_chars(&self.selected_profile_id, 16)
                            };
                            ui.add_enabled_ui(cloud_active && can_decompose, |ui| {
                                egui::ComboBox::from_id_salt("rig_decompose_profile_combo")
                                    .width(124.0)
                                    .selected_text(
                                        RichText::new(&prof_sel_text)
                                            .size(theme::text::MICRO)
                                            .color(theme::INK),
                                    )
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(
                                                self.selected_profile_id.is_empty(),
                                                "自动首选（优先支持编辑的已配置渠道）",
                                            )
                                            .clicked()
                                        {
                                            self.select_decompose_profile_auto();
                                        }
                                        for prof in profiles {
                                            let label = format_profile_option_label(prof);
                                            if ui
                                                .selectable_label(
                                                    self.selected_profile_id == prof.id,
                                                    &label,
                                                )
                                                .clicked()
                                            {
                                                self.selected_profile_id = prof.id.clone();
                                                let avail = profile_available_edit_models(prof);
                                                if self.decompose_model.trim().is_empty()
                                                    || !avail.iter().any(|m| m == self.decompose_model.trim())
                                                {
                                                    if let Some(first) = avail.first() {
                                                        self.decompose_model = first.clone();
                                                    }
                                                }
                                            }
                                        }
                                    });

                                ui.add_sized(
                                    vec2(118.0, 22.0),
                                    egui::TextEdit::singleline(&mut self.decompose_model)
                                        .desired_width(118.0)
                                        .font(FontId::proportional(theme::text::MICRO))
                                        .hint_text("自动默认模型"),
                                );

                                egui::ComboBox::from_id_salt("rig_decompose_model_pick")
                                    .width(42.0)
                                    .selected_text(RichText::new("选").size(10.0).color(theme::DIM))
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(
                                                self.decompose_model.trim().is_empty(),
                                                "自动默认模型",
                                            )
                                            .clicked()
                                        {
                                            self.decompose_model.clear();
                                        }
                                        for m in &model_candidates {
                                            if ui
                                                .selectable_label(self.decompose_model.trim() == m, m)
                                                .clicked()
                                            {
                                                self.decompose_model = m.clone();
                                            }
                                        }
                                    });
                            });

                            let plugin_sel_text = if self.selected_decomposer_plugin_id.is_empty() {
                                if self.decompose_mode == DecomposeModeChoice::IndustrialV4
                                    && has_v4_plugin_enabled
                                {
                                    "自动 (soulrig-v4)".to_owned()
                                } else if self.decompose_mode == DecomposeModeChoice::IndustrialV3
                                    && has_v3_plugin_enabled
                                {
                                    "自动 (seethrough-v3)".to_owned()
                                } else {
                                    "自动插件".to_owned()
                                }
                            } else {
                                truncate_chars(&self.selected_decomposer_plugin_id, 18)
                            };
                            ui.add_enabled_ui(can_decompose, |ui| {
                                egui::ComboBox::from_id_salt("rig_decomposer_plugin_combo")
                                    .width(128.0)
                                    .selected_text(
                                        RichText::new(&plugin_sel_text)
                                            .size(theme::text::MICRO)
                                            .color(theme::INK),
                                    )
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(
                                                self.selected_decomposer_plugin_id.is_empty(),
                                                "自动匹配已启用拆层器插件",
                                            )
                                            .clicked()
                                        {
                                            self.selected_decomposer_plugin_id.clear();
                                        }
                                        for plg in &decomposer_plugins {
                                            let status = if plg.enabled { "" } else { " [已禁用]" };
                                            let label = format!("{}{status}", plg.id);
                                            if ui
                                                .add_enabled(
                                                    plg.enabled,
                                                    egui::Button::new(label).selected(
                                                        self.selected_decomposer_plugin_id == plg.id,
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                self.selected_decomposer_plugin_id = plg.id.clone();
                                                if is_industrial_v4_plugin(plg) {
                                                    self.decompose_mode = DecomposeModeChoice::IndustrialV4;
                                                    self.decompose_mode_user_locked = true;
                                                } else if is_industrial_v3_plugin(plg) {
                                                    self.decompose_mode = DecomposeModeChoice::IndustrialV3;
                                                    self.decompose_mode_user_locked = true;
                                                }
                                            }
                                        }
                                    });
                            });
                        });
                    }
                }
            });

        if let Some(pid) = pick_project {
            if pid != self.selected_project_id || self.active_doc.is_none() {
                self.selected_project_id = pid.clone();
                self.set_banner(BannerTone::Info, "正在从 Core 加载 .soulrig 角色包…");
                self.send_bg(BgRequest::LoadSoulrig {
                    origin: origin.to_owned(),
                    project_id: pid,
                });
            }
        }
        if trigger_refresh {
            self.set_banner(BannerTone::Info, "正在刷新工程与热加载插件列表…");
            self.refresh_all(origin);
        }
        if trigger_microrig_build {
            self.pick_and_submit_microrig_image(ui.ctx(), origin);
        }
        if trigger_microrig_export && !self.selected_project_id.is_empty() {
            let out_dir = rfd::FileDialog::new()
                .set_title("选择 .microrig 导出目录（取消则存入工程默认 exports 目录）")
                .pick_folder();
            self.set_banner(BannerTone::Info, "正在执行反混合验边并导出标准 .microrig 包…");
            self.send_bg(BgRequest::ExportMicroRig {
                origin: origin.to_owned(),
                project_id: self.selected_project_id.clone(),
                output_dir: out_dir,
                decontaminate_edges: true,
            });
        }
        if trigger_decompose {
            self.pick_and_submit_decompose_image(ui.ctx(), origin);
        }
        if trigger_demo {
            self.set_banner(BannerTone::Info, "正在合成 16 层砚青演示角色并执行工业自动绑定…");
            self.send_bg(BgRequest::CreateDemo {
                origin: origin.to_owned(),
                name: "砚青 · 灵动演示".to_owned(),
            });
        }
        if trigger_import_psd {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Photoshop 分层文件", &["psd"])
                .pick_file()
            {
                self.submit_psd_file(origin, &path);
            }
        }
        if trigger_autorig && !self.selected_project_id.is_empty() {
            let pid = self.selected_project_id.clone();
            self.set_banner(BannerTone::Info, "正在按当前热加载插件预设重新自动绑定…");
            self.send_bg(BgRequest::AutoRig {
                origin: origin.to_owned(),
                project_id: pid,
            });
        }
        if trigger_avloop_i2v {
            self.request_avloop_i2v(Some(ui.ctx()), origin, profiles);
        }
        if trigger_avloop_pack_rig && !self.selected_project_id.is_empty() {
            let rig_name = self
                .active_doc
                .as_ref()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "stage_avatar".to_owned());
            let stage_dir_opt = {
                let t = self.avloop_target_stage_dir.trim();
                (!t.is_empty()).then(|| PathBuf::from(t))
            };
            self.set_banner(
                BannerTone::Info,
                "正在调用本机 FFmpeg (CREATE_NO_WINDOW) 编码双通道 Packed H.264/MP4 (.avloop)…",
            );
            self.send_bg(BgRequest::AvLoopPack {
                origin: origin.to_owned(),
                name: rig_name,
                source_video_path: None,
                png_sequence_dir: None,
                portrait_path: None,
                rig_id: Some(self.selected_project_id.clone()),
                key_color_hex: None,
                fps: self.avloop_fps,
                duration_seconds: self.avloop_duration_secs,
                push_to_stage: self.avloop_auto_push_stage,
                target_stage_dir: stage_dir_opt,
            });
        }
        if trigger_avloop_pack_video {
            if let Some(vpath) = rfd::FileDialog::new()
                .add_filter("视频文件", &["mp4", "webm", "mov"])
                .pick_file()
            {
                let stem = vpath
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("stage_video")
                    .to_owned();
                let key_opt = {
                    let k = self.avloop_key_color_hex.trim();
                    (!k.is_empty()).then(|| k.to_owned())
                };
                let stage_dir_opt = {
                    let t = self.avloop_target_stage_dir.trim();
                    (!t.is_empty()).then(|| PathBuf::from(t))
                };
                self.set_banner(
                    BannerTone::Info,
                    format!("正在将视频「{stem}」编码为左 RGB + 8px Guard Band + 右全分辨率 Alpha (.avloop)…"),
                );
                self.send_bg(BgRequest::AvLoopPack {
                    origin: origin.to_owned(),
                    name: stem,
                    source_video_path: Some(vpath),
                    png_sequence_dir: None,
                    portrait_path: None,
                    rig_id: None,
                    key_color_hex: key_opt,
                    fps: self.avloop_fps,
                    duration_seconds: self.avloop_duration_secs,
                    push_to_stage: self.avloop_auto_push_stage,
                    target_stage_dir: stage_dir_opt,
                });
            }
        }
        if trigger_avloop_pack_seq {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title("选择透明 PNG 序列帧目录")
                .pick_folder()
            {
                let stem = dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("png_seq")
                    .to_owned();
                let stage_dir_opt = {
                    let t = self.avloop_target_stage_dir.trim();
                    (!t.is_empty()).then(|| PathBuf::from(t))
                };
                self.set_banner(
                    BannerTone::Info,
                    format!("正在将透明 PNG 序列「{stem}」编码为双通道 Packed H.264/MP4 (.avloop)…"),
                );
                self.send_bg(BgRequest::AvLoopPack {
                    origin: origin.to_owned(),
                    name: stem,
                    source_video_path: None,
                    png_sequence_dir: Some(dir),
                    portrait_path: None,
                    rig_id: None,
                    key_color_hex: None,
                    fps: self.avloop_fps,
                    duration_seconds: self.avloop_duration_secs,
                    push_to_stage: self.avloop_auto_push_stage,
                    target_stage_dir: stage_dir_opt,
                });
            }
        }
        if trigger_avloop_push_stage {
            if let Some(bundle_dir) = self
                .last_avloop_pack
                .as_ref()
                .map(|pk| PathBuf::from(&pk.bundle_dir))
            {
                let stage_dir_opt = {
                    let t = self.avloop_target_stage_dir.trim();
                    (!t.is_empty()).then(|| PathBuf::from(t))
                };
                self.set_banner(
                    BannerTone::Info,
                    "正在推送 .avloop 包至 AgentSoul 舞台目录…",
                );
                self.send_bg(BgRequest::AvLoopPushStage {
                    origin: origin.to_owned(),
                    bundle_dir,
                    target_stage_dir: stage_dir_opt,
                });
            }
        }
    }

    fn draw_status_strip(&self, ui: &mut egui::Ui) {
        let tone_color = match self.banner_tone {
            BannerTone::Info => theme::ACCENT,
            BannerTone::Ok => theme::OK,
            BannerTone::Warn => theme::WARN,
            BannerTone::Err => theme::ERR,
        };
        let busy_suffix = if self.decompose_in_flight {
            "  [拆层中…]"
        } else if self.in_flight_ops > 0 || self.tts_busy {
            "  [后台处理中…]"
        } else {
            ""
        };
        let full_text = format!("{}{busy_suffix}", self.banner_text);
        let strip_w = ui.available_width();
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(18, 17, 46, 155))
            .corner_radius(CornerRadius::same(theme::RADIUS_SMALL))
            .stroke(Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(tone_color.r(), tone_color.g(), tone_color.b(), 95),
            ))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.set_width((strip_w - 26.0).max(200.0));
                ui.horizontal(|ui| {
                    let (dot_r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(dot_r.center(), 3.5, tone_color);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&full_text)
                                .size(theme::text::MICRO)
                                .color(theme::INK),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&full_text);
                });
            });
    }

    // ────────────────────────── 左栏：图层清单 + 热加载插件 ──────────────────────────

    fn draw_left_column(&mut self, ui: &mut egui::Ui, origin: &str, width: f32, height: f32) {
        let split_gap = 10.0;
        let total_gap = split_gap + ui.spacing().item_spacing.y;
        let top_h = ((height - total_gap) * 0.56).max(160.0);
        let bot_h = (height - total_gap - top_h).max(140.0);

        // 上半：图层语义与遮罩清单（含单图拆层与配准质量报告折叠区 + 语义变更重绑入口）
        let mut layer_updates: Vec<(String, SemanticPart, bool, bool)> = Vec::new();
        let mut toggle_report_expand = false;
        let mut trigger_semantic_rebind = false;
        let has_doc = self.active_doc.is_some();
        let can_rebind = has_doc && !self.selected_project_id.is_empty();
        let dirty_count = self.semantic_dirty_layers;
        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width((width - 24.0).max(180.0));
                ui.set_min_height((top_h - 24.0).max(136.0));
                ui.set_max_height((top_h - 24.0).max(136.0));

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("图层语义与遮罩")
                            .size(theme::text::SUBTITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    if let Some(doc) = &self.active_doc {
                        let count = if !doc.layers.is_empty() {
                            doc.layers.len()
                        } else {
                            doc.meshes.len()
                        };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            draw_badge(ui, &format!("{count} 层"), RIG_MINT);
                        });
                    }
                });
                if has_doc {
                    ui.add_space(5.0);
                    let rebind_label = if dirty_count > 0 {
                        format!("应用语义变更并重绑 ({dirty_count})")
                    } else {
                        "应用语义变更并重绑".to_owned()
                    };
                    if dirty_count > 0 {
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(46, 86, 94, 110))
                            .corner_radius(CornerRadius::same(7))
                            .stroke(Stroke::new(1.0_f32, RIG_MINT))
                            .inner_margin(Margin::symmetric(7, 5))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "已修改 {dirty_count} 处图层语义，点击下方按钮立即重算骨架/物理绑定。"
                                        ))
                                        .size(10.0)
                                        .color(RIG_MINT),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(3.0);
                                if theme::pill_button(
                                    ui,
                                    &rebind_label,
                                    can_rebind,
                                    vec2(ui.available_width(), 24.0),
                                )
                                .on_hover_text("将已修改的图层语义提交并重新执行自动绑定与物理链重建")
                                .clicked()
                                    && can_rebind
                                {
                                    trigger_semantic_rebind = true;
                                }
                            });
                    } else if theme::pill_button(
                        ui,
                        &rebind_label,
                        false,
                        vec2(ui.available_width(), 23.0),
                    )
                    .on_hover_text("按当前图层语义重新执行骨架与物理自动绑定")
                    .clicked()
                        && can_rebind
                    {
                        trigger_semantic_rebind = true;
                    }
                }
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .id_salt("rig_layers_scroll")
                    .max_width((width - 24.0).max(180.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some(report) = self.last_decompose_report.as_ref() {
                            draw_decompose_report_box(
                                ui,
                                report,
                                self.decompose_report_expanded,
                                &mut toggle_report_expand,
                            );
                            ui.add_space(6.0);
                        } else if matches!(
                            self.decompose_mode,
                            DecomposeModeChoice::IndustrialV4 | DecomposeModeChoice::IndustrialV3
                        ) {
                            draw_industrial_v3_ready_plates_card(
                                ui,
                                self.decompose_in_flight,
                                self.decompose_mode == DecomposeModeChoice::IndustrialV4,
                            );
                            ui.add_space(6.0);
                        }

                        let Some(doc) = self.active_doc.as_ref() else {
                            ui.label(
                                RichText::new("载入模型后可在此查看并修正每个图层的解剖学语义、左右侧与显隐遮罩。")
                                    .size(theme::text::MICRO)
                                    .color(theme::FAINT),
                            );
                            return;
                        };

                        // 收集当前图层视图
                        struct LayerRow {
                            id: String,
                            name: String,
                            semantic: SemanticPart,
                            visible: bool,
                            clipping: bool,
                            has_mask: bool,
                        }
                        let rows: Vec<LayerRow> = if !doc.layers.is_empty() {
                            doc.layers
                                .iter()
                                .map(|l| {
                                    let mesh = doc.mesh_by_id(&l.id);
                                    LayerRow {
                                        id: l.id.clone(),
                                        name: l.name.clone(),
                                        semantic: mesh.map(|m| m.semantic).unwrap_or(l.semantic),
                                        visible: mesh.map(|m| m.visible).unwrap_or(l.visible),
                                        clipping: l.clipping,
                                        has_mask: mesh.is_some_and(|m| !m.mask_meshes.is_empty()),
                                    }
                                })
                                .collect()
                        } else {
                            doc.meshes
                                .iter()
                                .map(|m| LayerRow {
                                    id: m.id.clone(),
                                    name: m.name.clone(),
                                    semantic: m.semantic,
                                    visible: m.visible,
                                    clipping: !m.mask_meshes.is_empty(),
                                    has_mask: !m.mask_meshes.is_empty(),
                                })
                                .collect()
                        };

                        for row in rows {
                            let mut vis = row.visible;
                            let mut sem = row.semantic;
                            let mut changed = false;

                            egui::Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(20, 20, 48, 128))
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0_f32, theme::EDGE))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui.checkbox(&mut vis, "").changed() {
                                            changed = true;
                                        }
                                        ui.label(
                                            RichText::new(truncate_chars(&row.name, 14))
                                                .size(theme::text::MICRO)
                                                .strong()
                                                .color(if vis { theme::INK } else { theme::FAINT }),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if row.has_mask {
                                                    draw_tiny_tag(ui, "遮罩", RIG_MINT);
                                                }
                                                if row.clipping {
                                                    draw_tiny_tag(ui, "剪贴", theme::LAVENDER);
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(3.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let combo_w = (ui.available_width() - 3.0 * 22.0 - 3.0 * 4.0 - 8.0)
                                            .clamp(72.0, 114.0);
                                        egui::ComboBox::from_id_salt(("rig_layer_sem", &row.id))
                                            .width(combo_w)
                                            .selected_text(
                                                RichText::new(semantic_part_label(sem))
                                                    .size(theme::text::MICRO)
                                                    .color(theme::DIM),
                                            )
                                            .show_ui(ui, |ui| {
                                                for part in ALL_SEMANTIC_PARTS {
                                                    if ui
                                                        .selectable_label(
                                                            sem == part,
                                                            semantic_part_label(part),
                                                        )
                                                        .clicked()
                                                    {
                                                        sem = part;
                                                        changed = true;
                                                    }
                                                }
                                                if ui
                                                    .selectable_label(
                                                        sem == SemanticPart::Unknown,
                                                        semantic_part_label(SemanticPart::Unknown),
                                                    )
                                                    .clicked()
                                                {
                                                    sem = SemanticPart::Unknown;
                                                    changed = true;
                                                }
                                            });

                                        let cur_side = semantic_part_side_code(sem);
                                        let supports_sides = semantic_part_supports_sides(sem);
                                        for code in ["L", "C", "R"] {
                                            let active = cur_side == code;
                                            let enabled = code == "C" || supports_sides;
                                            let btn = egui::Button::new(
                                                RichText::new(code)
                                                    .size(10.5)
                                                    .color(if active { theme::INK } else { theme::FAINT }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgba_unmultiplied(78, 126, 134, 185)
                                            } else {
                                                theme::GLASS_LO
                                            })
                                            .min_size(vec2(22.0, 20.0));
                                            if ui.add_enabled(enabled, btn).clicked() && !active {
                                                let next = semantic_part_with_side(sem, code);
                                                if next != sem {
                                                    sem = next;
                                                    changed = true;
                                                }
                                            }
                                        }
                                    });
                                });
                            ui.add_space(4.0);

                            if changed {
                                let sem_changed = sem != row.semantic;
                                layer_updates.push((row.id, sem, vis, sem_changed));
                            }
                        }
                    });
            });

        if toggle_report_expand {
            self.decompose_report_expanded = !self.decompose_report_expanded;
        }

        // 应用本地预览更新并提交后端
        if !layer_updates.is_empty() {
            let pid = self.selected_project_id.clone();
            let mut sem_delta_count = 0usize;
            if let Some(doc_arc) = self.active_doc.as_mut() {
                let doc_mut = Arc::make_mut(doc_arc);
                for (lid, sem, vis, sem_changed) in &layer_updates {
                    if *sem_changed {
                        sem_delta_count += 1;
                    }
                    if let Some(l) = doc_mut.layers.iter_mut().find(|x| &x.id == lid) {
                        l.semantic = *sem;
                        l.visible = *vis;
                    }
                    if let Some(m) = doc_mut.meshes.iter_mut().find(|x| &x.id == lid) {
                        m.semantic = *sem;
                        m.visible = *vis;
                    }
                }
            }
            if sem_delta_count > 0 {
                self.semantic_dirty_layers =
                    self.semantic_dirty_layers.saturating_add(sem_delta_count);
                self.set_banner(
                    BannerTone::Info,
                    format!(
                        "已修改 {} 处图层语义，请点击左栏「应用语义变更并重绑」重建骨架与物理链。",
                        self.semantic_dirty_layers
                    ),
                );
            }
            for (lid, sem, vis, _) in layer_updates {
                if !pid.is_empty() {
                    let side = side_api_value(semantic_part_side_code(sem)).to_owned();
                    self.send_bg(BgRequest::UpdateLayer {
                        origin: origin.to_owned(),
                        project_id: pid.clone(),
                        layer_id: lid,
                        semantic: semantic_part_slug(sem),
                        side,
                        visible: vis,
                    });
                }
            }
        }
        if trigger_semantic_rebind {
            self.apply_semantic_changes_and_rebind(origin);
        }

        ui.add_space(split_gap);

        // 下半：热加载插件平台面板
        let mut trigger_reload = false;
        let mut toggle_req: Option<(String, bool)> = None;

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width((width - 24.0).max(180.0));
                ui.set_min_height((bot_h - 24.0).max(116.0));
                ui.set_max_height((bot_h - 24.0).max(116.0));

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("热加载插件平台")
                            .size(theme::text::SUBTITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::pill_button(ui, "热重载插件", true, vec2(84.0, 24.0)).clicked() {
                            trigger_reload = true;
                        }
                    });
                });
                if !self.last_reload_summary.is_empty() {
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(&self.last_reload_summary)
                            .size(10.5)
                            .color(RIG_MINT),
                    );
                }
                ui.add_space(5.0);

                egui::ScrollArea::vertical()
                    .id_salt("rig_plugins_scroll")
                    .max_width((width - 24.0).max(180.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.plugins.is_empty() {
                            ui.label(
                                RichText::new("尚未发现插件，点击「热重载插件」扫描 rig-plugins 目录。")
                                    .size(theme::text::MICRO)
                                    .color(theme::FAINT),
                            );
                            return;
                        }
                        for plugin in &self.plugins {
                            let (badge_label, badge_col) = plugin_kind_badge(plugin.kind);
                            let mut enabled = plugin.enabled;
                            egui::Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(20, 20, 48, 128))
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0_f32, theme::EDGE))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui.checkbox(&mut enabled, "").changed() {
                                            toggle_req = Some((plugin.id.clone(), enabled));
                                        }
                                        ui.vertical(|ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(truncate_chars(&plugin.name, 14))
                                                        .size(theme::text::MICRO)
                                                        .strong()
                                                        .color(if enabled {
                                                            theme::INK
                                                        } else {
                                                            theme::FAINT
                                                        }),
                                                );
                                                draw_tiny_tag(ui, badge_label, badge_col);
                                                ui.label(
                                                    RichText::new(format!("v{}", plugin.version))
                                                        .size(10.0)
                                                        .color(theme::FAINT),
                                                );
                                            });
                                            if !plugin.description.is_empty() {
                                                ui.label(
                                                    RichText::new(truncate_chars(&plugin.description, 32))
                                                        .size(10.5)
                                                        .color(theme::DIM),
                                                );
                                            }
                                        });
                                    });
                                });
                            ui.add_space(4.0);
                        }
                    });
            });

        if trigger_reload {
            self.set_banner(BannerTone::Info, "正在零重启扫描并热重载插件目录…");
            self.send_bg(BgRequest::ReloadPlugins {
                origin: origin.to_owned(),
            });
        }
        if let Some((plugin_id, enabled)) = toggle_req {
            self.send_bg(BgRequest::TogglePlugin {
                origin: origin.to_owned(),
                plugin_id,
                enabled,
            });
        }
    }

    // ────────────────────────── 中栏：60fps OpenGL 交互舞台 + 语音口型 ──────────────────────────

    fn draw_center_stage(
        &mut self,
        ui: &mut egui::Ui,
        origin: &str,
        audio_engine: &NativeAudioEngine,
        width: f32,
        height: f32,
    ) {
        let col_top = ui.cursor().top();
        let item_gap = ui.spacing().item_spacing.y;
        let bottom_bar_reserve = 78.0 + 8.0 + item_gap;

        // 1. 舞台上方轻量调试开关条 + 快捷 3D 动作与环境光胶囊（先绘制获取折行后真实高度，绝不压出底栏口型条）
        let mut stage_pick_motion_id: Option<String> = None;
        let mut stage_stop_motion = false;
        let mut stage_pick_ambient: Option<AmbientLightPreset> = None;
        let mut stage_reset_ik = false;
        let stage_active_motion_id = self.motion_player.active_clip_id().map(str::to_owned);
        let stage_motion_playing = self.motion_player.is_playing();
        let show_stage_extended_strips = height >= 480.0 && self.active_doc.is_some();

        theme::glass_card()
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width((width - 20.0).max(260.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                    if toggle_chip(ui, "呼吸/眨眼", self.auto_idle_enabled) {
                        self.auto_idle_enabled = !self.auto_idle_enabled;
                        self.behavior.config.blink_enabled = self.auto_idle_enabled;
                        self.behavior.config.breath_enabled = self.auto_idle_enabled;
                    }
                    if toggle_chip(ui, "鼠标追视", self.gaze_follow_enabled) {
                        self.gaze_follow_enabled = !self.gaze_follow_enabled;
                        self.behavior.config.gaze_follow_enabled = self.gaze_follow_enabled;
                    }
                    if toggle_chip(ui, "自由拖手 (Soft-IK)", self.soft_ik_enabled) {
                        self.soft_ik_enabled = !self.soft_ik_enabled;
                        if !self.soft_ik_enabled {
                            self.ik_dragging_arm = None;
                        }
                    }
                    if self.soft_ik_enabled && ui.small_button("归位").clicked() {
                        stage_reset_ik = true;
                    }
                    if toggle_chip(ui, "线框", self.debug_overlay.show_wireframe) {
                        self.debug_overlay.show_wireframe = !self.debug_overlay.show_wireframe;
                    }
                    if toggle_chip(ui, "Deformer", self.debug_overlay.show_deformers) {
                        self.debug_overlay.show_deformers = !self.debug_overlay.show_deformers;
                    }
                    if toggle_chip(ui, "物理摆锤", self.debug_overlay.show_physics) {
                        self.debug_overlay.show_physics = !self.debug_overlay.show_physics;
                    }
                    self.draw_verify_backdrop_toggle(ui);
                    if toggle_chip(
                        ui,
                        self.stage_backdrop.label(),
                        matches!(
                            self.stage_backdrop,
                            StageBackdrop::MoonNight | StageBackdrop::Checkerboard
                        ),
                    ) {
                        self.stage_backdrop = self.stage_backdrop.next();
                    }
                    if !show_stage_extended_strips
                        && draw_ambient_swatch_chip(
                            ui,
                            self.ambient_preset.label(),
                            self.ambient_preset.swatch_color(),
                            self.ambient_preset != AmbientLightPreset::Natural,
                        )
                    {
                        stage_pick_ambient = Some(self.ambient_preset.next());
                    }
                    if ui
                        .small_button(format!("重置 ({:.0}%)", self.stage_zoom * 100.0))
                        .clicked()
                    {
                        self.stage_zoom = 0.96;
                        self.stage_pan = [0.0, 0.0];
                    }
                });

                if show_stage_extended_strips {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                        ui.label(
                            RichText::new("环境光")
                                .size(10.0)
                                .strong()
                                .color(theme::LAVENDER),
                        );
                        for preset in AmbientLightPreset::ALL {
                            let active = self.ambient_preset == preset;
                            if draw_ambient_swatch_chip(
                                ui,
                                preset.label(),
                                preset.swatch_color(),
                                active,
                            ) {
                                stage_pick_ambient = Some(preset);
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("快捷动作")
                                .size(10.0)
                                .strong()
                                .color(RIG_MINT),
                        );
                        const STAGE_QUICK_MOTIONS: [(&str, &str); 8] = [
                            ("free_idle", "呼吸待机"),
                            ("wave_hello", "挥手问好"),
                            ("heart_hands", "双手比心"),
                            ("point_explain", "优雅指点"),
                            ("gentle_stretch", "舒展伸懒腰"),
                            ("wink_playful", "俏皮眨眼"),
                            ("think_chin", "托腮思索"),
                            ("butterfly_twirl", "蝶影轻旋"),
                        ];
                        for (mid, label) in STAGE_QUICK_MOTIONS {
                            let active = stage_active_motion_id.as_deref() == Some(mid);
                            if toggle_chip(ui, label, active) {
                                stage_pick_motion_id = Some(mid.to_owned());
                            }
                        }
                        if stage_motion_playing && ui.small_button("停").clicked() {
                            stage_stop_motion = true;
                        }
                    });
                }
            });

        if stage_reset_ik {
            self.reset_arms_and_ik();
        }
        if let Some(preset) = stage_pick_ambient {
            self.set_ambient_preset(preset);
        }
        if stage_stop_motion {
            self.motion_player.stop(0.22);
        }
        if let Some(mid) = stage_pick_motion_id {
            if let Some(clip) = studio_rig::motion::find_builtin_motion(&mid) {
                self.play_motion_clip(clip);
            }
        }

        ui.add_space(8.0);

        let remaining_h = (col_top + height - ui.cursor().top()).max(0.0);
        let stage_h = (remaining_h - bottom_bar_reserve).max(200.0);

        // 2. 核心 60fps 交互舞台视口
        let (stage_rect, stage_resp) =
            ui.allocate_exact_size(vec2(width, stage_h), Sense::click_and_drag());
        let painter = ui.painter_at(stage_rect);

        // 绘制舞台底色
        paint_stage_backdrop(&painter, stage_rect, self.stage_backdrop);

        // 处理交互：Soft-IK 拖手标靶、追视、单击眨眼、滚轮缩放、中键/右键拖拽平移
        let mut interacting_now = false;
        let mut consumed_primary_for_ik = false;
        if self.soft_ik_enabled {
            if let Some(doc_arc) = self.active_doc.as_ref().map(Arc::clone) {
                let chains = resolve_arm_ik_chains(&doc_arc);
                let pointer_pos = ui.ctx().pointer_latest_pos();
                let primary_pressed = ui.ctx().input(|i| i.pointer.primary_pressed());
                let primary_down = ui.ctx().input(|i| i.pointer.primary_down());

                if primary_pressed && self.ik_dragging_arm.is_none() {
                    if let Some(ppos) = pointer_pos {
                        if stage_rect.contains(ppos) {
                            let mut best: Option<(IkArmSide, f32)> = None;
                            for chain in &chains {
                                let (_, _, wrist_c) = compute_ik_handle_canvas_points(
                                    chain,
                                    &self.runtime.params,
                                );
                                let w_screen = canvas_to_stage(
                                    wrist_c,
                                    &doc_arc,
                                    stage_rect,
                                    self.stage_pan,
                                    self.stage_zoom,
                                );
                                let dist = w_screen.distance(ppos);
                                if dist <= 26.0 && best.is_none_or(|(_, d)| dist < d) {
                                    best = Some((
                                        if chain.is_char_left {
                                            IkArmSide::Left
                                        } else {
                                            IkArmSide::Right
                                        },
                                        dist,
                                    ));
                                }
                            }
                            if let Some((side, _)) = best {
                                self.ik_dragging_arm = Some(side);
                                match side {
                                    IkArmSide::Left => self.ik_returning_l = false,
                                    IkArmSide::Right => self.ik_returning_r = false,
                                }
                                consumed_primary_for_ik = true;
                                interacting_now = true;
                            }
                        }
                    }
                }

                if let Some(drag_side) = self.ik_dragging_arm {
                    if primary_down {
                        if let Some(ppos) = pointer_pos {
                            let is_left = drag_side == IkArmSide::Left;
                            if let Some(chain) = chains.iter().find(|c| c.is_char_left == is_left) {
                                let cpos = stage_to_canvas(
                                    ppos,
                                    &doc_arc,
                                    stage_rect,
                                    self.stage_pan,
                                    self.stage_zoom,
                                );
                                let (nx, ny) = canvas_point_to_ik_normalized(chain, cpos);
                                self.apply_soft_ik_target(drag_side, nx, ny, 1.0);
                            }
                        }
                        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                        consumed_primary_for_ik = true;
                        interacting_now = true;
                    } else {
                        self.ik_dragging_arm = None;
                        if self.ik_auto_return {
                            match drag_side {
                                IkArmSide::Left => self.ik_returning_l = true,
                                IkArmSide::Right => self.ik_returning_r = true,
                            }
                        }
                        consumed_primary_for_ik = true;
                        interacting_now = true;
                    }
                }
            }
        }

        if let Some(pointer) = ui.ctx().pointer_hover_pos() {
            if stage_rect.contains(pointer) {
                if self.gaze_follow_enabled {
                    let nx = ((pointer.x - stage_rect.center().x)
                        / (stage_rect.width() * 0.5).max(1.0))
                    .clamp(-1.0, 1.0);
                    let ny = -((pointer.y - stage_rect.center().y)
                        / (stage_rect.height() * 0.5).max(1.0))
                    .clamp(-1.0, 1.0);
                    self.behavior.set_look_target(nx, ny);
                }
                let scroll_y = ui.ctx().input(|i| i.smooth_scroll_delta.y);
                if scroll_y.abs() > 0.1 {
                    let factor = 1.08_f32.powf(scroll_y / 32.0);
                    self.stage_zoom = (self.stage_zoom * factor).clamp(0.25, 4.0);
                    interacting_now = true;
                }
            } else if self.gaze_follow_enabled {
                self.behavior.set_look_target(0.0, 0.0);
            }
        }
        if !consumed_primary_for_ik && stage_resp.clicked_by(egui::PointerButton::Primary) {
            self.behavior.trigger_blink();
            interacting_now = true;
        }
        if stage_resp.dragged_by(egui::PointerButton::Middle)
            || stage_resp.dragged_by(egui::PointerButton::Secondary)
        {
            let delta = stage_resp.drag_delta();
            self.stage_pan[0] = (self.stage_pan[0] + delta.x).clamp(-600.0, 600.0);
            self.stage_pan[1] = (self.stage_pan[1] + delta.y).clamp(-600.0, 600.0);
            interacting_now = true;
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        self.stage_interacting = interacting_now;

        // 求值当前帧并提交 OpenGL 渲染（或回退 CPU 软光栅）
        let mut empty_demo_clicked = false;
        let mut empty_decompose_clicked = false;
        let ambient_cfg = self.ambient_preset.to_config();
        let mat_25d_cfg = self.material_25d;
        if let Some(evaluated) = self.step_and_evaluate(ui.ctx(), audio_engine) {
            let state_25d = Render25DState::from_params(mat_25d_cfg, &self.runtime.params);
            let gl_err_snapshot = self.gl_init_error.lock().ok().and_then(|e| e.clone());
            if self.has_gl && gl_err_snapshot.is_none() {
                if let Some(doc_arc) = self.active_doc.as_ref().map(Arc::clone) {
                    let eval_arc = Arc::new(evaluated);
                    let state_25d_arc = Arc::new(state_25d);
                    let renderer_arc = Arc::clone(&self.gl_renderer);
                    let init_err_arc = Arc::clone(&self.gl_init_error);
                    let pan = self.stage_pan;
                    let zoom = self.stage_zoom;
                    let debug_opts = self.debug_overlay;

                    let callback = egui::PaintCallback {
                        rect: stage_rect,
                        callback: Arc::new(eframe::egui_glow::CallbackFn::new(
                            move |info, gl_painter| {
                                let gl = gl_painter.gl();
                                let vp = info.viewport_in_pixels();
                                if vp.width_px <= 0 || vp.height_px <= 0 {
                                    return;
                                }
                                let Ok(mut guard) = renderer_arc.lock() else {
                                    return;
                                };
                                if guard.is_none() {
                                    match SoulRigGlRenderer::new(gl) {
                                        Ok(renderer) => *guard = Some(renderer),
                                        Err(err) => {
                                            if let Ok(mut e) = init_err_arc.lock() {
                                                *e = Some(format!(
                                                    "OpenGL 渲染器初始化失败，已切换至 CPU 软光栅：{err}"
                                                ));
                                            }
                                            return;
                                        }
                                    }
                                }
                                if let Some(renderer) = guard.as_mut() {
                                    let gl_vp = GlViewport {
                                        x: vp.left_px,
                                        y: vp.from_bottom_px,
                                        width: vp.width_px,
                                        height: vp.height_px,
                                    };
                                    let pan_px = [
                                        pan[0] * info.pixels_per_point,
                                        pan[1] * info.pixels_per_point,
                                    ];
                                    if let Err(err) = renderer.render_with_25d(
                                        gl,
                                        &doc_arc,
                                        &eval_arc,
                                        gl_vp,
                                        pan_px,
                                        zoom,
                                        debug_opts,
                                        ambient_cfg,
                                        &state_25d_arc,
                                    ) {
                                        if let Ok(mut e) = init_err_arc.lock() {
                                            *e = Some(format!(
                                                "OpenGL 渲染报错，已切换至 CPU 软光栅：{err}"
                                            ));
                                        }
                                    }
                                }
                            },
                        )),
                    };
                    painter.add(callback);
                }
            } else {
                // 无 GL 上下文或 GL 初始化失败：优雅回退到 CPU 软光栅纹理预览（同步 2.5D 预览与离屏隔离组）
                let cpu_25d = Cpu25DPreviewConfig::from(&state_25d);
                self.paint_cpu_fallback(
                    ui.ctx(),
                    &painter,
                    stage_rect,
                    &evaluated,
                    ambient_cfg,
                    cpu_25d,
                );
                if let Some(err_msg) = gl_err_snapshot {
                    painter.text(
                        pos2(stage_rect.left() + 12.0, stage_rect.top() + 12.0),
                        Align2::LEFT_TOP,
                        err_msg,
                        FontId::proportional(theme::text::MICRO),
                        theme::WARN,
                    );
                }
            }

            // 开启「自由拖手 (Soft-IK)」时，在舞台上纯矢量绘制左右手腕半透明靶心与柔光骨架连线
            if self.soft_ik_enabled {
                if let Some(doc_ref) = self.active_doc.as_ref() {
                    let chains = resolve_arm_ik_chains(doc_ref);
                    paint_soft_ik_handles(
                        &painter,
                        doc_ref,
                        &chains,
                        &self.runtime.params,
                        stage_rect,
                        self.stage_pan,
                        self.stage_zoom,
                        self.ik_dragging_arm,
                        ui.ctx().pointer_hover_pos(),
                    );
                }
            }

            // 舞台左上角 Moonlight Obsidian 玻璃胶囊信息标（兼容 SoulRig v4 / v3）
            if let Some(doc) = self.active_doc.as_ref() {
                let gen_str = doc.metadata.get("generator").and_then(|v| v.as_str());
                let version_tag = match gen_str {
                    Some("studio-rig.autorig.v4") => Some(("SoulRig v4", theme::LAVENDER)),
                    Some("studio-rig.autorig.v3") => Some(("SoulRig v3", RIG_MINT)),
                    _ => None,
                };
                let layers_n = doc.layers.len().max(doc.meshes.len());
                let badge_text = format!(
                    "{} · {}x{} · {} 层{}",
                    truncate_chars(&doc.name, 16),
                    doc.canvas.width,
                    doc.canvas.height,
                    layers_n,
                    version_tag
                        .map(|(t, _)| format!(" · {t}"))
                        .unwrap_or_default()
                );
                let badge_accent = version_tag.map(|(_, c)| c).unwrap_or(theme::INK);
                let galley = painter.layout_no_wrap(
                    badge_text,
                    FontId::proportional(10.5),
                    badge_accent,
                );
                let pill_rect = Rect::from_min_size(
                    pos2(stage_rect.left() + 12.0, stage_rect.top() + 10.0),
                    vec2((galley.size().x + 18.0).min(stage_rect.width() - 24.0), 22.0),
                );
                painter.rect_filled(
                    pill_rect,
                    CornerRadius::same(11),
                    Color32::from_rgba_unmultiplied(12, 16, 36, 178),
                );
                painter.rect_stroke(
                    pill_rect,
                    CornerRadius::same(11),
                    Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(
                            badge_accent.r(),
                            badge_accent.g(),
                            badge_accent.b(),
                            if version_tag.is_some() { 120 } else { 58 },
                        ),
                    ),
                    StrokeKind::Inside,
                );
                painter.galley(
                    pos2(pill_rect.left() + 9.0, pill_rect.center().y - galley.size().y * 0.5),
                    galley,
                    theme::INK,
                );
            }

            // 舞台左下角交互提示角标
            let stage_hint = if self.soft_ik_enabled {
                "拖动 L/R 手腕靶心自由牵引双臂 · 移动鼠标追视 · 滚轮缩放 · 右键平移"
            } else {
                "移动鼠标追视 · 左键眨眼 · 滚轮缩放 · 右键/中键拖拽平移"
            };
            painter.text(
                pos2(stage_rect.left() + 12.0, stage_rect.bottom() - 10.0),
                Align2::LEFT_BOTTOM,
                stage_hint,
                FontId::proportional(10.5),
                Color32::from_rgba_unmultiplied(214, 210, 240, 155),
            );
        } else {
            // 干净引导空态
            let center = stage_rect.center();
            let card_rect = Rect::from_center_size(
                center,
                vec2((stage_rect.width() - 40.0).clamp(250.0, 420.0), 196.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(card_rect)
                    .layout(egui::Layout::top_down(egui::Align::Center)),
            );
            theme::glass_raised().show(&mut child, |ui| {
                ui.vertical_centered(|ui| {
                    let (icon_r, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    theme::glyph(ui.painter(), icon_r.center(), 10, RIG_MINT);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("灵动工坊 60fps 实时舞台已就位")
                            .size(theme::text::TITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("一键对单图立绘自动拆层（PNG/JPG/WebP）、生成 16 层砚青演示角色，或直接拖入图片 / 分层 .psd 文件。")
                            .size(theme::text::MICRO)
                            .color(theme::DIM),
                    );
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        if theme::primary_button(
                            ui,
                            if self.decompose_in_flight {
                                "拆层中…"
                            } else {
                                "单图一键拆层"
                            },
                            !self.decompose_in_flight,
                            vec2(126.0, 32.0),
                        )
                        .clicked()
                        {
                            empty_decompose_clicked = true;
                        }
                        if ui
                            .add_enabled_ui(self.in_flight_ops == 0, |ui| {
                                theme::pill_button(ui, "新建砚青演示角色", true, vec2(138.0, 32.0))
                            })
                            .inner
                            .clicked()
                        {
                            empty_demo_clicked = true;
                        }
                    });
                });
            });
        }

        // 文件拖放悬浮高亮层（同时支持分层 .psd 与 PNG/JPG/JPEG/WebP 单图一键拆层）
        let hovered_files = ui.ctx().input(|i| i.raw.hovered_files.clone());
        if !hovered_files.is_empty() {
            let mut has_psd = false;
            let mut has_img = false;
            for f in &hovered_files {
                if let Some(p) = &f.path {
                    if p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("psd"))
                    {
                        has_psd = true;
                    } else if is_supported_decompose_image_path(p) {
                        has_img = true;
                    }
                }
            }
            let (drop_hint, border_col) = if self.decompose_in_flight {
                (
                    "当前正在拆层，请等待本次完成后再拖入新文件".to_owned(),
                    theme::WARN,
                )
            } else if has_psd && !has_img {
                ("松开鼠标即可导入分层 .psd 并自动绑定".to_owned(), RIG_MINT)
            } else if has_img && !has_psd {
                (
                    format!(
                        "松开鼠标即可单图一键拆层（{}）并自动绑定",
                        self.decompose_mode.label()
                    ),
                    RIG_MINT,
                )
            } else {
                (
                    format!(
                        "松开鼠标即可导入分层 .psd 或单图拆层（{}）",
                        self.decompose_mode.label()
                    ),
                    RIG_MINT,
                )
            };
            painter.rect_filled(
                stage_rect,
                CornerRadius::same(theme::RADIUS_CARD),
                Color32::from_rgba_unmultiplied(20, 44, 52, 165),
            );
            painter.rect_stroke(
                stage_rect.shrink(3.0),
                CornerRadius::same(theme::RADIUS_CARD),
                Stroke::new(2.0_f32, border_col),
                StrokeKind::Inside,
            );
            painter.text(
                stage_rect.center(),
                Align2::CENTER_CENTER,
                drop_hint,
                FontId::proportional(theme::text::TITLE),
                theme::INK,
            );
        }

        // 舞台 Moonlight Obsidian 双层液态玻璃画框收口（外环浅碧柔光 + 内环珠光描边 + 顶部 1px 内高光）
        painter.rect_stroke(
            stage_rect,
            CornerRadius::same(theme::RADIUS_CARD),
            Stroke::new(1.0_f32, theme::EDGE),
            StrokeKind::Inside,
        );
        painter.rect_stroke(
            stage_rect.shrink(1.5),
            CornerRadius::same(theme::RADIUS_CARD.saturating_sub(2)),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(132, 224, 214, 46)),
            StrokeKind::Inside,
        );
        if stage_rect.width() > 40.0 {
            let r = theme::RADIUS_CARD as f32;
            painter.line_segment(
                [
                    pos2(stage_rect.left() + r, stage_rect.top() + 1.0),
                    pos2(stage_rect.right() - r, stage_rect.top() + 1.0),
                ],
                Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 52)),
            );
            painter.line_segment(
                [
                    pos2(stage_rect.left() + r, stage_rect.bottom() - 1.0),
                    pos2(stage_rect.right() - r, stage_rect.bottom() - 1.0),
                ],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 72)),
            );
        }

        if empty_decompose_clicked {
            if self.workstation == RigWorkstation::MicroMotion {
                self.pick_and_submit_microrig_image(ui.ctx(), origin);
            } else {
                self.pick_and_submit_decompose_image(ui.ctx(), origin);
            }
        }
        if empty_demo_clicked {
            self.set_banner(BannerTone::Info, "正在合成 16 层砚青演示角色并执行工业自动绑定…");
            self.send_bg(BgRequest::CreateDemo {
                origin: origin.to_owned(),
                name: "砚青 · 灵动演示".to_owned(),
            });
        }

        ui.add_space(8.0);

        // 3. 舞台底部紧凑「砚青原声语音口型联调条」
        self.draw_lip_sync_bar(ui, audio_engine, width);
    }

    fn draw_lip_sync_bar(
        &mut self,
        ui: &mut egui::Ui,
        audio_engine: &NativeAudioEngine,
        width: f32,
    ) {
        let mut speak_clicked = false;
        let mut sim_clicked = false;
        let mut stop_clicked = false;
        let inner_w = (width - 22.0).max(258.0);

        theme::glass_card()
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(inner_w);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("语音口型联调")
                            .size(theme::text::CAPTION)
                            .strong()
                            .color(theme::INK),
                    );
                    // 实时口型电平条（窄宽下略收窄，留足播放状态展示空间）
                    let meter_w = if inner_w < 360.0 { 72.0 } else { 96.0 };
                    let (bar_rect, _) = ui.allocate_exact_size(vec2(meter_w, 10.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(5), theme::GLASS_LO);
                    let fill_w = (bar_rect.width() * self.lip_level_display.clamp(0.0, 1.0)).max(0.0);
                    if fill_w > 1.0 {
                        let fill_rect = Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height()));
                        ui.painter().rect_filled(fill_rect, CornerRadius::same(5), RIG_MINT);
                    }
                    ui.painter().rect_stroke(
                        bar_rect,
                        CornerRadius::same(5),
                        Stroke::new(1.0_f32, theme::EDGE),
                        StrokeKind::Inside,
                    );
                    if let Some(sess) = &self.lip_sync {
                        let status = format!("播放中 · {}", sess.label);
                        ui.add(
                            egui::Label::new(RichText::new(&status).size(10.5).color(RIG_MINT))
                                .truncate(),
                        )
                        .on_hover_text(status);
                    }
                });
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    let playing = self.lip_sync.is_some();
                    let avail = ui.available_width();
                    let narrow = avail < 360.0 || (playing && avail < 410.0);
                    let gap = if narrow { 4.0 } else { 6.0 };
                    ui.spacing_mut().item_spacing.x = gap;

                    let (speak_label, speak_min_w): (&str, f32) = if self.tts_busy {
                        ("合成中…", if narrow { 72.0 } else { 94.0 })
                    } else if narrow {
                        ("原声试说", 74.0)
                    } else {
                        ("砚青原声试说话", 114.0)
                    };
                    let speak_galley_w = ui
                        .painter()
                        .layout_no_wrap(
                            speak_label.to_owned(),
                            FontId::proportional(theme::text::BODY),
                            Color32::WHITE,
                        )
                        .size()
                        .x;
                    let speak_w = speak_min_w.max((speak_galley_w + 14.0).ceil());

                    let (sim_label, sim_min_w): (&str, f32) = if narrow {
                        ("模拟语流", 70.0)
                    } else {
                        ("模拟语流测试", 92.0)
                    };
                    let sim_galley_w = ui
                        .painter()
                        .layout_no_wrap(
                            sim_label.to_owned(),
                            FontId::proportional(theme::text::CAPTION),
                            theme::DIM,
                        )
                        .size()
                        .x;
                    let sim_actual_w = sim_min_w.max((sim_galley_w + 22.0).ceil());

                    let stop_btn_w = if playing {
                        let stop_galley_w = ui
                            .painter()
                            .layout_no_wrap(
                                "停止".to_owned(),
                                FontId::proportional(theme::text::MICRO),
                                theme::INK,
                            )
                            .size()
                            .x;
                        38.0_f32.max((stop_galley_w + 14.0).ceil())
                    } else {
                        0.0
                    };
                    let gaps_w = gap * if playing { 3.0 } else { 2.0 };
                    let min_input_w = if playing && narrow {
                        64.0
                    } else if narrow {
                        72.0
                    } else {
                        96.0
                    };
                    let input_w = (avail - speak_w - sim_actual_w - stop_btn_w - gaps_w)
                        .max(min_input_w);

                    ui.add_sized(
                        vec2(input_w, 26.0),
                        egui::TextEdit::singleline(&mut self.tts_text)
                            .desired_width(input_w)
                            .hint_text("输入让角色说的话…"),
                    );
                    let can_speak = !self.tts_busy && !self.tts_text.trim().is_empty();
                    if theme::primary_button(
                        ui,
                        speak_label,
                        can_speak,
                        vec2(speak_w, 26.0),
                    )
                    .on_hover_text("调用本机砚青原声 TTS（127.0.0.1:8899）实时驱动角色口型")
                    .clicked()
                    {
                        speak_clicked = true;
                    }
                    if theme::pill_button(ui, sim_label, false, vec2(sim_min_w, 26.0))
                        .on_hover_text("离线生成 3.6 秒模拟语流测试口型与口腔遮罩")
                        .clicked()
                    {
                        sim_clicked = true;
                    }
                    if playing {
                        let stop_btn = egui::Button::new(
                            RichText::new("停止")
                                .size(theme::text::MICRO)
                                .color(theme::INK),
                        )
                        .fill(Color32::from_rgba_unmultiplied(126, 52, 74, 175))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(255, 140, 160, 140),
                        ))
                        .corner_radius(CornerRadius::same(7))
                        .min_size(vec2(stop_btn_w, 26.0));
                        if ui.add_sized(vec2(stop_btn_w, 26.0), stop_btn).clicked() {
                            stop_clicked = true;
                        }
                    }
                });
            });

        if speak_clicked {
            self.start_yanqing_tts();
        }
        if sim_clicked {
            audio_engine.stop_clip();
            let mono = synthesize_simulated_speech_pcm(SAMPLE_RATE, 3.6);
            self.lip_sync = Some(LipSyncSession {
                mono_f32: mono,
                sample_rate: SAMPLE_RATE,
                duration_ms: 3600,
                started_at: Instant::now(),
                use_audio_engine: false,
                label: "离线模拟语流".to_owned(),
            });
            self.set_banner(
                BannerTone::Ok,
                "已启动离线模拟语流口型测试（3.6 秒），可直接观察口腔遮罩与牙齿开合。",
            );
        }
        if stop_clicked {
            self.stop_lip_sync_playback(audio_engine);
        }
    }

    fn stop_lip_sync_playback(&mut self, audio_engine: &NativeAudioEngine) {
        audio_engine.stop_clip();
        self.lip_sync = None;
        self.behavior.stop_lip_sync();
        self.lip_level_display = 0.0;
    }

    fn start_yanqing_tts(&mut self) {
        let text = self.tts_text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.tts_busy = true;
        self.set_banner(
            BannerTone::Info,
            "正在请求本机砚青原声 TTS（127.0.0.1:8899）…",
        );
        let tx = self.reply_tx.clone();
        if let Err(err) = thread::Builder::new()
            .name("studio-rig-tts".to_owned())
            .spawn(move || {
                let res = fetch_local_yanqing_tts(&text);
                let _ = tx.send(BgReply::TtsAudioReady(res));
            })
        {
            self.tts_busy = false;
            self.set_banner(
                BannerTone::Err,
                format!("启动本机 TTS 后台线程失败：{err}"),
            );
        }
    }

    // ────────────────────────── 每帧物理/行为求值与 CPU 回退 ──────────────────────────

    fn step_and_evaluate(
        &mut self,
        ctx: &egui::Context,
        audio_engine: &NativeAudioEngine,
    ) -> Option<EvaluatedFrame> {
        let now = Instant::now();
        let real_dt = self
            .last_frame_instant
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(1.0 / 60.0);
        self.last_frame_instant = Some(now);
        if real_dt > 0.0005 && real_dt < 0.5 {
            let inst_fps = (1.0 / real_dt).clamp(1.0, 240.0);
            self.fps_ema = self.fps_ema * 0.90 + inst_fps * 0.10;
        }

        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.05);
        let doc = self.active_doc.as_ref()?.clone();

        // 1. 平滑过渡快捷表情目标到 base_params（按模型参数边界先钳位目标，防止窄范围模型失焦永久空转）
        if self.expr_lerping {
            let k = 1.0 - (-10.0 * dt).exp();
            let mut max_diff = 0.0_f32;
            for (pid, &target) in &self.expr_targets {
                let clamped_target = doc
                    .parameter_def(pid)
                    .map(|p| p.clamp(target))
                    .unwrap_or(target);
                let cur = self
                    .base_params
                    .get(pid)
                    .copied()
                    .or_else(|| doc.parameter_def(pid).map(|p| p.default))
                    .unwrap_or(0.0);
                let next = cur + (clamped_target - cur) * k;
                let clamped = doc.parameter_def(pid).map(|p| p.clamp(next)).unwrap_or(next);
                max_diff = max_diff.max((clamped_target - clamped).abs());
                self.base_params.insert(pid.clone(), clamped);
            }
            if max_diff < 0.004 {
                for (pid, &target) in &self.expr_targets {
                    let clamped_target = doc
                        .parameter_def(pid)
                        .map(|p| p.clamp(target))
                        .unwrap_or(target);
                    self.base_params.insert(pid.clone(), clamped_target);
                }
                self.expr_lerping = false;
            }
        }

        // 1b. SoulRig v4：Soft-IK 松手/归位平滑收敛，以及 6 套手势 80ms 挤压拉伸推进
        let ik_decay = 1.0 - (-10.0 * dt).exp();
        if self.ik_returning_l {
            let w = self
                .base_params
                .get(PARAM_ARM_L_IK_WEIGHT)
                .copied()
                .unwrap_or(0.0);
            let x = self.base_params.get(PARAM_ARM_L_IK_X).copied().unwrap_or(0.0);
            let y = self.base_params.get(PARAM_ARM_L_IK_Y).copied().unwrap_or(0.0);
            let nw = w * (1.0 - ik_decay);
            let nx = x * (1.0 - ik_decay);
            let ny = y * (1.0 - ik_decay);
            if nw.abs() < 0.005 && nx.abs() < 0.005 && ny.abs() < 0.005 {
                self.base_params.insert(PARAM_ARM_L_IK_WEIGHT.to_owned(), 0.0);
                self.base_params.insert(PARAM_ARM_L_IK_X.to_owned(), 0.0);
                self.base_params.insert(PARAM_ARM_L_IK_Y.to_owned(), 0.0);
                self.ik_returning_l = false;
            } else {
                self.base_params.insert(PARAM_ARM_L_IK_WEIGHT.to_owned(), nw);
                self.base_params.insert(PARAM_ARM_L_IK_X.to_owned(), nx);
                self.base_params.insert(PARAM_ARM_L_IK_Y.to_owned(), ny);
            }
        }
        if self.ik_returning_r {
            let w = self
                .base_params
                .get(PARAM_ARM_R_IK_WEIGHT)
                .copied()
                .unwrap_or(0.0);
            let x = self.base_params.get(PARAM_ARM_R_IK_X).copied().unwrap_or(0.0);
            let y = self.base_params.get(PARAM_ARM_R_IK_Y).copied().unwrap_or(0.0);
            let nw = w * (1.0 - ik_decay);
            let nx = x * (1.0 - ik_decay);
            let ny = y * (1.0 - ik_decay);
            if nw.abs() < 0.005 && nx.abs() < 0.005 && ny.abs() < 0.005 {
                self.base_params.insert(PARAM_ARM_R_IK_WEIGHT.to_owned(), 0.0);
                self.base_params.insert(PARAM_ARM_R_IK_X.to_owned(), 0.0);
                self.base_params.insert(PARAM_ARM_R_IK_Y.to_owned(), 0.0);
                self.ik_returning_r = false;
            } else {
                self.base_params.insert(PARAM_ARM_R_IK_WEIGHT.to_owned(), nw);
                self.base_params.insert(PARAM_ARM_R_IK_X.to_owned(), nx);
                self.base_params.insert(PARAM_ARM_R_IK_Y.to_owned(), ny);
            }
        }
        let (gest_val_l, _squash_l, twist_l) = self.gesture_l.update(dt);
        let (gest_val_r, _squash_r, twist_r) = self.gesture_r.update(dt);

        // 2. 更新语音口型 RMS 包络
        let mut session_finished = false;
        if let Some(sess) = &self.lip_sync {
            let elapsed_ms = if sess.use_audio_engine && audio_engine.is_clip_playing() {
                audio_engine
                    .clip_position_ms()
                    .unwrap_or_else(|| sess.started_at.elapsed().as_millis() as u64)
            } else {
                sess.started_at.elapsed().as_millis() as u64
            };
            if let Some(window) = sess.sample_window_at(elapsed_ms) {
                self.behavior.drive_lip_sync_from_pcm_f32(window);
            } else {
                self.behavior.stop_lip_sync();
                session_finished = true;
            }
        }
        if session_finished {
            self.lip_sync = None;
        }

        // 3. 微风脉冲叠加到物理求解器
        let gust_wind = if self.wind_gust_timer > 0.0 {
            self.wind_gust_timer = (self.wind_gust_timer - dt).max(0.0);
            let t = self.wind_gust_timer / 1.8;
            (t * std::f32::consts::PI).sin().max(0.0) * 1.45
        } else {
            0.0
        };
        self.physics.set_wind(gust_wind, 0.0);

        // 4. 在临时参数帧中先叠加自然行为（眨眼/呼吸/鼠标追视/语音口型），再叠加 3D 动作时间轴（5 层混合器保护鼠标追视 & 真声播报保护口型），最后驱动手势过渡与物理摆锤
        let mut frame_params = self.base_params.clone();
        self.behavior.config.blink_enabled = self.auto_idle_enabled;
        self.behavior.config.breath_enabled = self.auto_idle_enabled;
        self.behavior.config.gaze_follow_enabled = self.gaze_follow_enabled;
        self.behavior.update(&doc, &mut frame_params, dt);
        let saved_lip_mouth = if self.behavior.is_lip_sync_active() {
            frame_params.get(PARAM_MOUTH_OPEN_Y).copied()
        } else {
            None
        };
        let saved_gaze = if self.gaze_follow_enabled {
            Some((
                frame_params.get(PARAM_EYE_BALL_X).copied(),
                frame_params.get(PARAM_EYE_BALL_Y).copied(),
            ))
        } else {
            None
        };
        let motion_drives_gl = self.motion_player.is_playing()
            && self.motion_player.drives_param(PARAM_HAND_L_GESTURE);
        let motion_drives_gr = self.motion_player.is_playing()
            && self.motion_player.drives_param(PARAM_HAND_R_GESTURE);
        self.motion_player.update(&doc, &mut frame_params, dt);
        if let Some(m) = saved_lip_mouth {
            frame_params.insert(PARAM_MOUTH_OPEN_Y.to_owned(), m);
        }
        if let Some((gx, gy)) = saved_gaze {
            if let Some(x) = gx {
                frame_params.insert(PARAM_EYE_BALL_X.to_owned(), x);
            }
            if let Some(y) = gy {
                frame_params.insert(PARAM_EYE_BALL_Y.to_owned(), y);
            }
        }
        if !motion_drives_gl {
            frame_params.insert(PARAM_HAND_L_GESTURE.to_owned(), gest_val_l);
            if twist_l.abs() > 1e-4 {
                let cur_wl = frame_params
                    .get(PARAM_ARM_L_WRIST)
                    .copied()
                    .unwrap_or(0.0);
                let next_wl = doc
                    .parameter_def(PARAM_ARM_L_WRIST)
                    .map(|p| p.clamp(cur_wl + twist_l))
                    .unwrap_or((cur_wl + twist_l).clamp(-60.0, 60.0));
                frame_params.insert(PARAM_ARM_L_WRIST.to_owned(), next_wl);
            }
        }
        if !motion_drives_gr {
            frame_params.insert(PARAM_HAND_R_GESTURE.to_owned(), gest_val_r);
            if twist_r.abs() > 1e-4 {
                let cur_wr = frame_params
                    .get(PARAM_ARM_R_WRIST)
                    .copied()
                    .unwrap_or(0.0);
                let next_wr = doc
                    .parameter_def(PARAM_ARM_R_WRIST)
                    .map(|p| p.clamp(cur_wr + twist_r))
                    .unwrap_or((cur_wr + twist_r).clamp(-60.0, 60.0));
                frame_params.insert(PARAM_ARM_R_WRIST.to_owned(), next_wr);
            }
        }
        // Soft-IK 主动拖拽/归位时覆盖当前帧的 IK 通道，确保手腕标靶拖拽即时响应
        if self.ik_dragging_arm == Some(IkArmSide::Left) || self.ik_returning_l {
            for pid in [PARAM_ARM_L_IK_X, PARAM_ARM_L_IK_Y, PARAM_ARM_L_IK_WEIGHT] {
                if let Some(&v) = self.base_params.get(pid) {
                    frame_params.insert(pid.to_owned(), v);
                }
            }
        }
        if self.ik_dragging_arm == Some(IkArmSide::Right) || self.ik_returning_r {
            for pid in [PARAM_ARM_R_IK_X, PARAM_ARM_R_IK_Y, PARAM_ARM_R_IK_WEIGHT] {
                if let Some(&v) = self.base_params.get(pid) {
                    frame_params.insert(pid.to_owned(), v);
                }
            }
        }
        self.physics.step(&doc, &mut frame_params, dt);

        self.lip_level_display = if self.lip_sync.is_some() {
            self.behavior.current_lip_envelope()
        } else {
            self.lip_level_display * (1.0 - (-12.0 * dt).exp())
        };
        self.runtime.params = frame_params;

        let chains = self.physics.debug_chains(&doc);
        Some(self.runtime.evaluate(&doc, chains))
    }

    fn paint_cpu_fallback(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        stage_rect: Rect,
        evaluated: &EvaluatedFrame,
        ambient: AmbientLightConfig,
        preview_25d: Cpu25DPreviewConfig,
    ) {
        let Some(doc) = self.active_doc.as_ref() else {
            return;
        };
        if self.cpu_rasterizer.is_none() && self.cpu_rasterizer_error.is_none() {
            match CpuRasterizer::from_document(doc) {
                Ok(raster) => self.cpu_rasterizer = Some(raster),
                Err(err) => {
                    self.cpu_rasterizer_error = Some(format!("CPU 软光栅初始化失败：{err}"));
                }
            }
        }
        if let Some(err_msg) = &self.cpu_rasterizer_error {
            painter.text(
                pos2(stage_rect.left() + 12.0, stage_rect.top() + 34.0),
                Align2::LEFT_TOP,
                err_msg,
                FontId::proportional(theme::text::MICRO),
                theme::ERR,
            );
            return;
        }
        // CPU 回退限制到 ~20fps 与 360x440 内部缓冲，防止软光栅吃满主线程
        if self.cpu_preview_tex.is_none()
            || self.last_cpu_render_at.elapsed() >= Duration::from_millis(50)
        {
            if let Some(raster) = self.cpu_rasterizer.as_ref() {
                let rw = 360u32;
                let rh = 440u32;
                if let Ok(rgba) =
                    raster.render_rgba_with_25d(doc, evaluated, rw, rh, None, ambient, preview_25d)
                {
                    let img = ColorImage::from_rgba_unmultiplied([rw as usize, rh as usize], &rgba);
                    match self.cpu_preview_tex.as_mut() {
                        Some(tex) => tex.set(img, TextureOptions::LINEAR),
                        None => {
                            self.cpu_preview_tex = Some(ctx.load_texture(
                                "soulrig_cpu_fallback",
                                img,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }
                    self.last_cpu_render_at = Instant::now();
                }
            }
        }
        if let Some(tex) = &self.cpu_preview_tex {
            let src = tex.size_vec2();
            let scale = (stage_rect.width() / src.x)
                .min(stage_rect.height() / src.y)
                * self.stage_zoom.clamp(0.25, 4.0);
            let draw_sz = src * scale;
            let draw_rect = Rect::from_center_size(
                stage_rect.center() + vec2(self.stage_pan[0], self.stage_pan[1]),
                draw_sz,
            );
            painter.image(
                tex.id(),
                draw_rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }

    fn apply_soft_ik_target(&mut self, side: IkArmSide, nx: f32, ny: f32, weight: f32) {
        let cx = nx.clamp(-1.0, 1.0);
        let cy = ny.clamp(-1.0, 1.0);
        let cw = weight.clamp(0.0, 1.0);
        match side {
            IkArmSide::Left => {
                self.base_params.insert(PARAM_ARM_L_IK_X.to_owned(), cx);
                self.base_params.insert(PARAM_ARM_L_IK_Y.to_owned(), cy);
                self.base_params
                    .insert(PARAM_ARM_L_IK_WEIGHT.to_owned(), cw);
            }
            IkArmSide::Right => {
                self.base_params.insert(PARAM_ARM_R_IK_X.to_owned(), cx);
                self.base_params.insert(PARAM_ARM_R_IK_Y.to_owned(), cy);
                self.base_params
                    .insert(PARAM_ARM_R_IK_WEIGHT.to_owned(), cw);
            }
        }
    }

    /// 显式应用图层语义变更并触发后端重新自动绑定。
    fn apply_semantic_changes_and_rebind(&mut self, origin: &str) {
        if self.selected_project_id.is_empty() {
            self.set_banner(
                BannerTone::Warn,
                "当前为本地预览模式，请先载入或创建服务端工程后再执行语义重绑。",
            );
            return;
        }
        let pid = self.selected_project_id.clone();
        let dirty = self.semantic_dirty_layers;
        self.semantic_dirty_layers = 0;
        self.set_banner(
            BannerTone::Info,
            if dirty > 0 {
                format!("正在应用 {dirty} 处图层语义变更并重新执行自动绑定…")
            } else {
                "正在按当前图层语义重新执行自动绑定…".to_owned()
            },
        );
        self.send_bg(BgRequest::AutoRig {
            origin: origin.to_owned(),
            project_id: pid,
        });
    }

    // ────────────────────────── 右栏：自由手臂/手势 + 2.5D光影 + 动作 + 表情 + 分类参数 + 物理 + 导出 ──────────────────────────

    fn draw_right_column(&mut self, ui: &mut egui::Ui, origin: &str, width: f32, height: f32) {
        egui::ScrollArea::vertical()
            .id_salt("rig_right_inspector_scroll")
            .auto_shrink([false, false])
            .max_width(width)
            .max_height(height)
            .show(ui, |ui| {
                ui.set_width((width - 14.0).max(180.0));
                self.draw_arms_and_gesture_card(ui);
                ui.add_space(10.0);
                self.draw_lighting_25d_card(ui);
                ui.add_space(10.0);
                self.draw_motions_card(ui);
                ui.add_space(10.0);
                self.draw_expressions_card(ui);
                ui.add_space(10.0);
                self.draw_parameters_card(ui, origin);
                ui.add_space(10.0);
                self.draw_physics_card(ui, origin);
                ui.add_space(10.0);
                self.draw_export_card(ui, origin);
            });
    }

    /// 次世代「✨ 2.5D 类 3D 光影」实时调校面板。
    fn draw_lighting_25d_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("✨ 2.5D 类 3D 光影")
                                .size(theme::text::SUBTITLE)
                                .strong()
                                .color(theme::INK),
                        )
                        .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("默认").clicked() {
                            self.material_25d = Material25DConfig::default();
                            changed = true;
                        }
                        if toggle_chip(
                            ui,
                            if self.material_25d.enabled { "已启用" } else { "已关闭" },
                            self.material_25d.enabled,
                        ) {
                            self.material_25d.enabled = !self.material_25d.enabled;
                            changed = true;
                        }
                    });
                });
                ui.add_space(6.0);

                // 风味预设快捷胶囊
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    if ui
                        .small_button("柔光立绘")
                        .on_hover_text("柔和日系二游前侧光 + 细腻天使环与水润虹膜")
                        .clicked()
                    {
                        self.material_25d = Material25DConfig::default();
                        changed = true;
                    }
                    if ui
                        .small_button("月夜轮廓")
                        .on_hover_text("8600K 冷月 SS Rim Light + 轻侧光，突出发丝轮廓")
                        .clicked()
                    {
                        self.material_25d = Material25DConfig {
                            enabled: true,
                            light_azimuth_deg: -58.0,
                            light_elevation_deg: 28.0,
                            toon_strength: 0.48,
                            toon_softness: 0.14,
                            rim_strength: 0.92,
                            rim_temp_kelvin: 8600.0,
                            rim_radius_px: 2.6,
                            hair_angel_ring_strength: 0.65,
                            iris_parallax_strength: 0.65,
                            iris_cornea_gloss: 0.62,
                            ..self.material_25d
                        };
                        changed = true;
                    }
                    if ui
                        .small_button("暖阳侧光")
                        .on_hover_text("3800K 暖金侧逆光 + 强 Toon 立体层次")
                        .clicked()
                    {
                        self.material_25d = Material25DConfig {
                            enabled: true,
                            light_azimuth_deg: 48.0,
                            light_elevation_deg: 42.0,
                            toon_strength: 0.62,
                            toon_softness: 0.16,
                            rim_strength: 0.78,
                            rim_temp_kelvin: 3800.0,
                            rim_radius_px: 2.4,
                            hair_angel_ring_strength: 0.72,
                            iris_parallax_strength: 0.58,
                            iris_cornea_gloss: 0.55,
                            ..self.material_25d
                        };
                        changed = true;
                    }
                });
                ui.add_space(6.0);

                ui.add_enabled_ui(self.material_25d.enabled, |ui| {
                    let mut slider_row = |ui: &mut egui::Ui,
                                          label: &str,
                                          val: &mut f32,
                                          range: std::ops::RangeInclusive<f32>,
                                          decimals: usize,
                                          suffix: &str| {
                        ui.horizontal(|ui| {
                            let row_w = ui.available_width();
                            let slider_total_w = (row_w * 0.54).clamp(98.0, 138.0);
                            ui.spacing_mut().slider_width = (slider_total_w - 48.0).max(50.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(label)
                                        .size(theme::text::MICRO)
                                        .color(theme::DIM),
                                )
                                .truncate(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let mut s = egui::Slider::new(val, range)
                                    .fixed_decimals(decimals)
                                    .show_value(true);
                                if !suffix.is_empty() {
                                    s = s.suffix(suffix);
                                }
                                if ui.add_sized(vec2(slider_total_w, 18.0), s).changed() {
                                    changed = true;
                                }
                            });
                        });
                    };

                    slider_row(
                        ui,
                        "光源方位角",
                        &mut self.material_25d.light_azimuth_deg,
                        -180.0..=180.0,
                        0,
                        "°",
                    );
                    slider_row(
                        ui,
                        "光源仰角",
                        &mut self.material_25d.light_elevation_deg,
                        -85.0..=85.0,
                        0,
                        "°",
                    );
                    slider_row(
                        ui,
                        "Toon 侧光强度",
                        &mut self.material_25d.toon_strength,
                        0.0..=1.0,
                        2,
                        "",
                    );
                    slider_row(
                        ui,
                        "Toon 过渡柔和",
                        &mut self.material_25d.toon_softness,
                        0.04..=0.50,
                        2,
                        "",
                    );
                    slider_row(
                        ui,
                        "SS Rim 强度",
                        &mut self.material_25d.rim_strength,
                        0.0..=1.5,
                        2,
                        "",
                    );
                    slider_row(
                        ui,
                        "SS Rim 色温",
                        &mut self.material_25d.rim_temp_kelvin,
                        2500.0..=12000.0,
                        0,
                        "K",
                    );
                    slider_row(
                        ui,
                        "发丝天使环",
                        &mut self.material_25d.hair_angel_ring_strength,
                        0.0..=1.5,
                        2,
                        "",
                    );
                    slider_row(
                        ui,
                        "虹膜视差深度",
                        &mut self.material_25d.iris_parallax_strength,
                        0.0..=1.5,
                        2,
                        "",
                    );
                    slider_row(
                        ui,
                        "角膜水润微光",
                        &mut self.material_25d.iris_cornea_gloss,
                        0.0..=1.5,
                        2,
                        "",
                    );
                });

                ui.add_space(5.0);
                // 边缘光色温色块预览 + Offscreen 隔离组开关
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                    let rgb = self.material_25d.rim_color_rgb();
                    let swatch = Color32::from_rgb(
                        (rgb[0] * 255.0).round() as u8,
                        (rgb[1] * 255.0).round() as u8,
                        (rgb[2] * 255.0).round() as u8,
                    );
                    draw_tiny_tag(
                        ui,
                        &format!("Rim {:.0}K", self.material_25d.rim_temp_kelvin),
                        swatch,
                    );
                    if ui
                        .checkbox(
                            &mut self.material_25d.isolated_groups_enabled,
                            "Offscreen 隔离组 (RGBA16F)",
                        )
                        .on_hover_text(
                            "将 RenderGroupMode::Isolated 渲染组先绘入可复用 RGBA16F 离屏 FBO 再一次性合成，彻底消除半透明叠层重影",
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });
            });

        if changed {
            self.cpu_preview_tex = None;
        }
    }

    fn draw_arms_and_gesture_card(&mut self, ui: &mut egui::Ui) {
        let mut pick_gesture_slot: Option<u8> = None;
        let mut trigger_reset_ik = false;
        let mut pick_ambient: Option<AmbientLightPreset> = None;

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("自由手臂与手势 (v4)")
                                .size(theme::text::SUBTITLE)
                                .strong()
                                .color(theme::INK),
                        )
                        .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("归位").clicked() {
                            trigger_reset_ik = true;
                        }
                    });
                });
                ui.add_space(6.0);

                // 1. Soft-IK 舞台拖手开关 + 松手自动归位
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                    if toggle_chip(ui, "自由拖手 (Soft-IK)", self.soft_ik_enabled) {
                        self.soft_ik_enabled = !self.soft_ik_enabled;
                        if !self.soft_ik_enabled {
                            self.ik_dragging_arm = None;
                        }
                    }
                    ui.checkbox(&mut self.ik_auto_return, "松手归位")
                        .on_hover_text("勾选后松开鼠标靶心平滑复位；取消勾选可悬停摆 Pose");
                });
                if self.soft_ik_enabled {
                    ui.add(
                        egui::Label::new(
                            RichText::new("在舞台上直接拖拽 L / R 手腕靶心即可实时牵引双臂屈肘跟随。")
                                .size(10.0)
                                .color(RIG_MINT),
                        )
                        .wrap(),
                    );
                }

                ui.add_space(6.0);
                // 2. 6 套手势快捷切换条（左手 / 右手独立或联动，采用自动折行防窄屏溢出）
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                    ui.label(
                        RichText::new("手势 (80ms)")
                            .size(10.5)
                            .color(theme::DIM),
                    );
                    for scope in GestureHandScope::ALL {
                        let active = self.gesture_hand_scope == scope;
                        if toggle_chip(ui, scope.label(), active) {
                            self.gesture_hand_scope = scope;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                    for (slot, label, tip) in HAND_GESTURE_SLOTS {
                        let sel = match self.gesture_hand_scope {
                            GestureHandScope::Both => {
                                self.gesture_target_l == slot && self.gesture_target_r == slot
                            }
                            GestureHandScope::Left => self.gesture_target_l == slot,
                            GestureHandScope::Right => self.gesture_target_r == slot,
                        };
                        if theme::pill_button(ui, label, sel, vec2(46.0, 24.0))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            pick_gesture_slot = Some(slot);
                        }
                    }
                });

                ui.add_space(6.0);
                // 3. 左右手腕旋转滑块（ParamArmLWrist / ParamArmRWrist）
                for (pid, label) in [
                    (PARAM_ARM_L_WRIST, "左腕旋转"),
                    (PARAM_ARM_R_WRIST, "右腕旋转"),
                ] {
                    let (min, max, def) = self
                        .active_doc
                        .as_ref()
                        .and_then(|d| d.parameter_def(pid))
                        .map(|p| (p.min, p.max, p.default))
                        .unwrap_or((-60.0, 60.0, 0.0));
                    let val = self.base_params.entry(pid.to_owned()).or_insert(def);
                    ui.horizontal(|ui| {
                        let row_w = ui.available_width();
                        let slider_total_w = (row_w * 0.56).clamp(100.0, 142.0);
                        ui.spacing_mut().slider_width = (slider_total_w - 48.0).max(52.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(label)
                                    .size(theme::text::MICRO)
                                    .color(theme::DIM),
                            )
                            .truncate(),
                        )
                        .on_hover_text(pid);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let slider = egui::Slider::new(val, min..=max)
                                .fixed_decimals(1)
                                .suffix("°")
                                .show_value(true);
                            let _ = ui.add_sized(vec2(slider_total_w, 18.0), slider);
                        });
                    });
                }

                ui.add_space(6.0);
                // 4. 环境光色乘与舞台光效预览（4 档直驱 AmbientLightConfig）
                ui.label(
                    RichText::new("舞台环境光色乘")
                        .size(10.5)
                        .color(theme::DIM),
                );
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for preset in AmbientLightPreset::ALL {
                        if draw_ambient_swatch_chip(
                            ui,
                            preset.label(),
                            preset.swatch_color(),
                            self.ambient_preset == preset,
                        ) {
                            pick_ambient = Some(preset);
                        }
                    }
                });
            });

        if trigger_reset_ik {
            self.reset_arms_and_ik();
        }
        if let Some(slot) = pick_gesture_slot {
            self.trigger_hand_gesture(slot);
        }
        if let Some(preset) = pick_ambient {
            self.set_ambient_preset(preset);
        }
    }

    fn draw_motions_card(&mut self, ui: &mut egui::Ui) {
        let clips = builtin_motion_clips();
        let total_clips = clips.len();
        let mut pick_clip_idx: Option<usize> = None;
        let mut stop_clicked = false;
        let active_id = self.motion_player.active_clip_id().map(str::to_owned);
        let progress = self.motion_player.progress();
        let is_playing = self.motion_player.is_playing();

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("3D 自由动作编舞 ({total_clips})"))
                            .size(theme::text::SUBTITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if is_playing && ui.small_button("停止").clicked() {
                            stop_clicked = true;
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (idx, clip) in clips.iter().enumerate() {
                        let sel = active_id.as_deref() == Some(clip.id.as_str());
                        if theme::pill_button(ui, &clip.name, sel, vec2(66.0, 26.0))
                            .on_hover_text(&clip.description)
                            .clicked()
                        {
                            pick_clip_idx = Some(idx);
                        }
                    }
                });
                if is_playing {
                    ui.add_space(6.0);
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .desired_height(5.0)
                            .fill(RIG_MINT),
                    );
                }
            });

        if stop_clicked {
            self.motion_player.stop(0.22);
        }
        if let Some(idx) = pick_clip_idx {
            if let Some(clip) = clips.into_iter().nth(idx) {
                self.play_motion_clip(clip);
            }
        }
    }

    fn draw_expressions_card(&mut self, ui: &mut egui::Ui) {
        let mut pick_quick: Option<QuickExpression> = None;
        let mut pick_doc_expr: Option<usize> = None;

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("快捷表情预设")
                        .size(theme::text::SUBTITLE)
                        .strong()
                        .color(theme::INK),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for expr in QuickExpression::ALL {
                        let sel = self.active_expression == Some(expr);
                        if theme::pill_button(ui, expr.label(), sel, vec2(48.0, 26.0)).clicked() {
                            pick_quick = Some(expr);
                        }
                    }
                });

                if let Some(doc) = &self.active_doc {
                    if !doc.expressions.is_empty() {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("模型内嵌表情")
                                .size(10.5)
                                .color(theme::FAINT),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                            for (idx, exp) in doc.expressions.iter().enumerate() {
                                if ui.small_button(&exp.name).clicked() {
                                    pick_doc_expr = Some(idx);
                                }
                            }
                        });
                    }
                }
            });

        if let Some(expr) = pick_quick {
            self.motion_player.stop(0.18);
            self.active_expression = Some(expr);
            self.expr_targets.clear();
            for (pid, val) in expr.target_params() {
                self.expr_targets.insert(pid.to_owned(), val);
            }
            self.expr_lerping = true;
        }
        if let Some(idx) = pick_doc_expr {
            self.motion_player.stop(0.18);
            if let Some(doc) = self.active_doc.as_ref() {
                if let Some(exp) = doc.expressions.get(idx) {
                    let mut tmp = RigRuntime::from_document(doc);
                    tmp.apply_expression(doc, exp, 1.0);
                    self.active_expression = None;
                    self.expr_targets = tmp.params;
                    self.expr_lerping = true;
                }
            }
        }
    }

    fn draw_parameters_card(&mut self, ui: &mut egui::Ui, origin: &str) {
        let mut reset_clicked = false;
        let mut save_clicked = false;
        let has_doc = self.active_doc.is_some();

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("分类参数滑块")
                            .size(theme::text::SUBTITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(has_doc, egui::Button::new("重置默认").small()).clicked() {
                            reset_clicked = true;
                        }
                    });
                });
                ui.add_space(5.0);
                // 4 分类参数页签（自动折行防止 1080x720 横向溢出）
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for cat in ParamSliderCategory::ALL {
                        let active = self.param_category == cat;
                        if toggle_chip(ui, cat.label(), active) {
                            self.param_category = cat;
                        }
                    }
                });
                if self.param_category == ParamSliderCategory::HeadGaze && self.gaze_follow_enabled {
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("提示：关闭「鼠标追视」后可自由手动锁定转头与视线滑块。")
                                .size(10.0)
                                .color(theme::FAINT),
                        )
                        .wrap(),
                    );
                } else if self.param_category == ParamSliderCategory::PhysicsOut {
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("实时显示物理摆锤输出值；拖动可手动预览物理形变幅度。")
                                .size(10.0)
                                .color(theme::FAINT),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(6.0);

                let is_physics_tab = self.param_category == ParamSliderCategory::PhysicsOut;
                for &(pid, label, fallback_min, fallback_max, fallback_def) in
                    self.param_category.sliders()
                {
                    let (min, max, def) = self
                        .active_doc
                        .as_ref()
                        .and_then(|d| d.parameter_def(pid))
                        .map(|p| (p.min, p.max, p.default))
                        .unwrap_or((fallback_min, fallback_max, fallback_def));
                    let mut live_val = if is_physics_tab {
                        self.runtime
                            .params
                            .get(pid)
                            .copied()
                            .or_else(|| self.base_params.get(pid).copied())
                            .unwrap_or(def)
                    } else {
                        *self.base_params.entry(pid.to_owned()).or_insert(def)
                    };
                    ui.horizontal(|ui| {
                        let row_w = ui.available_width();
                        let slider_total_w = (row_w * 0.54).clamp(100.0, 140.0);
                        ui.spacing_mut().slider_width = (slider_total_w - 48.0).max(52.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(label)
                                    .size(theme::text::MICRO)
                                    .color(theme::DIM),
                            )
                            .truncate(),
                        )
                        .on_hover_text(pid);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let slider = egui::Slider::new(&mut live_val, min..=max)
                                .fixed_decimals(2)
                                .show_value(true);
                            if ui.add_sized(vec2(slider_total_w, 18.0), slider).changed() {
                                self.base_params.insert(pid.to_owned(), live_val);
                                if is_physics_tab {
                                    self.runtime.params.insert(pid.to_owned(), live_val);
                                } else {
                                    self.motion_player.stop(0.18);
                                    self.expr_lerping = false;
                                    self.active_expression = None;
                                }
                            }
                        });
                    });
                }

                ui.add_space(8.0);
                if theme::pill_button(ui, "保存到工程", has_doc, vec2(ui.available_width(), 28.0))
                    .clicked()
                    && has_doc
                {
                    save_clicked = true;
                }
            });

        if reset_clicked {
            if let Some(doc) = self.active_doc.as_ref() {
                self.motion_player.stop(0.0);
                self.base_params = doc.default_param_map();
                self.active_expression = Some(QuickExpression::Neutral);
                self.expr_lerping = false;
                self.set_banner(BannerTone::Info, "全部参数已恢复工程默认值。");
            }
        }
        if save_clicked && !self.selected_project_id.is_empty() {
            if let Some(doc) = self.active_doc.as_ref() {
                let mut filtered = HashMap::new();
                for p in &doc.parameters {
                    if let Some(&v) = self.base_params.get(&p.id) {
                        if v.is_finite() {
                            filtered.insert(p.id.clone(), p.clamp(v));
                        }
                    }
                }
                self.set_banner(BannerTone::Info, "正在将当前参数保存为工程默认姿态…");
                self.send_bg(BgRequest::SaveParameters {
                    origin: origin.to_owned(),
                    project_id: self.selected_project_id.clone(),
                    values: filtered,
                });
            }
        }
    }

    fn draw_physics_card(&mut self, ui: &mut egui::Ui, origin: &str) {
        let has_doc = self.active_doc.is_some();
        let group_choices: Vec<(String, String)> = self
            .active_doc
            .as_ref()
            .map(|d| {
                d.physics_groups
                    .iter()
                    .map(|g| (g.id.clone(), g.name.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let mut phys_changed = false;
        let mut group_switched = false;
        let mut trigger_gust = false;
        let mut trigger_stabilize = false;
        let mut trigger_save = false;

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("物理摆锤微调")
                        .size(theme::text::SUBTITLE)
                        .strong()
                        .color(theme::INK),
                );
                ui.add_space(6.0);

                if !group_choices.is_empty() {
                    let cur_name = self
                        .selected_physics_group
                        .as_deref()
                        .and_then(|gid| group_choices.iter().find(|(id, _)| id == gid))
                        .map(|(_, n)| n.as_str())
                        .unwrap_or("全部物理组");
                    egui::ComboBox::from_id_salt("rig_physics_group_combo")
                        .width(ui.available_width())
                        .selected_text(RichText::new(cur_name).size(theme::text::MICRO).color(theme::INK))
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(self.selected_physics_group.is_none(), "全部物理组")
                                .clicked()
                            {
                                self.selected_physics_group = None;
                                group_switched = true;
                            }
                            for (gid, gname) in &group_choices {
                                if ui
                                    .selectable_label(
                                        self.selected_physics_group.as_deref() == Some(gid.as_str()),
                                        gname,
                                    )
                                    .clicked()
                                {
                                    self.selected_physics_group = Some(gid.clone());
                                    group_switched = true;
                                }
                            }
                        });
                    ui.add_space(6.0);
                }

                let mut slider_row = |ui: &mut egui::Ui, label: &str, val: &mut f32, range: std::ops::RangeInclusive<f32>| {
                    ui.horizontal(|ui| {
                        let row_w = ui.available_width();
                        let slider_total_w = (row_w * 0.56).clamp(108.0, 142.0);
                        ui.spacing_mut().slider_width = (slider_total_w - 48.0).max(56.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(label)
                                    .size(theme::text::MICRO)
                                    .color(theme::DIM),
                            )
                            .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_sized(
                                    vec2(slider_total_w, 18.0),
                                    egui::Slider::new(val, range).fixed_decimals(2),
                                )
                                .changed()
                            {
                                phys_changed = true;
                            }
                        });
                    });
                };

                slider_row(ui, "环境风力 wind", &mut self.phys_wind, -2.5..=2.5);
                slider_row(ui, "重力强度 gravity", &mut self.phys_gravity, 0.2..=2.5);
                slider_row(ui, "发丝阻尼 damping", &mut self.phys_damping, 0.8..=15.0);
                slider_row(ui, "刚度响应 stiffness", &mut self.phys_stiffness, 0.25..=3.0);

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::pill_button(ui, "吹一阵微风", true, vec2(96.0, 26.0)).clicked() {
                        trigger_gust = true;
                    }
                    if ui.small_button("稳态归位").clicked() {
                        trigger_stabilize = true;
                    }
                });
                ui.add_space(6.0);
                if theme::pill_button(
                    ui,
                    "保存物理设置",
                    has_doc,
                    vec2(ui.available_width(), 28.0),
                )
                .clicked()
                    && has_doc
                {
                    trigger_save = true;
                }
            });

        if group_switched {
            if let Some(doc) = self.active_doc.clone() {
                self.sync_physics_sliders_from_doc(&doc);
            }
        }
        if phys_changed {
            self.pending_physics_edit = Some(PendingPhysicsEdit {
                group_id: self.selected_physics_group.clone(),
                wind: self.phys_wind,
                gravity: self.phys_gravity,
                damping: self.phys_damping,
                stiffness: self.phys_stiffness,
            });
        }
        if trigger_gust {
            self.wind_gust_timer = 1.8;
            self.set_banner(BannerTone::Info, "一阵清风拂过发丝与蝶翼饰品…");
        }
        if trigger_stabilize {
            if let Some(doc) = self.active_doc.as_ref() {
                let mut params = self.base_params.clone();
                self.physics.stabilize(doc, &mut params);
                self.wind_gust_timer = 0.0;
            }
        }
        if trigger_save && !self.selected_project_id.is_empty() {
            self.set_banner(BannerTone::Info, "正在保存物理参数到工程…");
            self.send_bg(BgRequest::SavePhysics {
                origin: origin.to_owned(),
                project_id: self.selected_project_id.clone(),
                group_id: self.selected_physics_group.clone(),
                stiffness: self.phys_stiffness,
                damping: self.phys_damping,
                wind: self.phys_wind,
                gravity: self.phys_gravity,
            });
        }
    }

    fn draw_export_card(&mut self, ui: &mut egui::Ui, origin: &str) {
        let has_doc = self.active_doc.is_some() && !self.selected_project_id.is_empty();
        let enabled_exporters: Vec<(String, String)> = self
            .plugins
            .iter()
            .filter(|p| p.enabled && p.kind == RigPluginKind::Exporter)
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();

        let mut export_soulrig = false;
        let mut export_microrig = false;
        let mut export_psd = false;
        let mut export_gif = false;
        let mut export_plugin_id: Option<String> = None;

        theme::glass_card()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("一键工业导出")
                        .size(theme::text::SUBTITLE)
                        .strong()
                        .color(theme::INK),
                );
                ui.add_space(6.0);

                let full_w = ui.available_width();
                if ui
                    .add_enabled_ui(has_doc && self.in_flight_ops == 0, |ui| {
                        theme::pill_button(ui, "导出 .microrig 精品微动包", true, vec2(full_w, 28.0))
                    })
                    .inner
                    .clicked()
                {
                    export_microrig = true;
                }
                ui.add_space(5.0);
                if ui
                    .add_enabled_ui(has_doc, |ui| {
                        theme::pill_button(ui, "导出 .soulrig 开放包", false, vec2(full_w, 28.0))
                    })
                    .inner
                    .clicked()
                {
                    export_soulrig = true;
                }
                ui.add_space(5.0);
                if ui
                    .add_enabled_ui(has_doc, |ui| {
                        theme::pill_button(ui, "导出 Cubism 标准 .psd", false, vec2(full_w, 28.0))
                    })
                    .inner
                    .clicked()
                {
                    export_psd = true;
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    RichText::new("循环动画 GIF 动作预设")
                        .size(theme::text::MICRO)
                        .color(theme::DIM),
                );
                ui.add_space(4.0);
                let cur_motion = GIF_MOTION_OPTIONS[self.gif_motion_idx.min(GIF_MOTION_OPTIONS.len() - 1)];
                egui::ComboBox::from_id_salt("rig_gif_motion_combo")
                    .width(full_w)
                    .selected_text(
                        RichText::new(format!("{} ({})", cur_motion.1, cur_motion.0))
                            .size(theme::text::MICRO)
                            .color(theme::INK),
                    )
                    .show_ui(ui, |ui| {
                        for (idx, (slug, label)) in GIF_MOTION_OPTIONS.iter().enumerate() {
                            if ui
                                .selectable_label(self.gif_motion_idx == idx, format!("{label} ({slug})"))
                                .clicked()
                            {
                                self.gif_motion_idx = idx;
                            }
                        }
                    });
                ui.add_space(6.0);
                if theme::primary_button(
                    ui,
                    "渲染循环动画 .gif 并入图库",
                    has_doc && self.in_flight_ops == 0,
                    vec2(full_w, 30.0),
                )
                .clicked()
                {
                    export_gif = true;
                }

                if !enabled_exporters.is_empty() {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("已启用导出器插件")
                            .size(theme::text::MICRO)
                            .color(theme::DIM),
                    );
                    ui.add_space(4.0);
                    for (pid, pname) in &enabled_exporters {
                        if ui
                            .add_enabled_ui(has_doc, |ui| {
                                theme::pill_button(
                                    ui,
                                    &format!("插件导出 · {}", truncate_chars(pname, 14)),
                                    false,
                                    vec2(full_w, 26.0),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            export_plugin_id = Some(pid.clone());
                        }
                        ui.add_space(4.0);
                    }
                }

                if !self.last_export_summary.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(&self.last_export_summary)
                            .size(10.5)
                            .color(theme::OK),
                    );
                }
            });

        let project_id = self.selected_project_id.clone();
        if export_microrig {
            let out_dir = rfd::FileDialog::new()
                .set_title("选择 .microrig 导出目录（取消则存入工程默认 exports 目录）")
                .pick_folder();
            self.set_banner(BannerTone::Info, "正在反混合验边并导出标准 .microrig 包…");
            self.send_bg(BgRequest::ExportMicroRig {
                origin: origin.to_owned(),
                project_id: project_id.clone(),
                output_dir: out_dir,
                decontaminate_edges: true,
            });
        }
        if export_soulrig {
            let default_name = format!("{project_id}.soulrig");
            if let Some(dest) = rfd::FileDialog::new()
                .add_filter("SoulRig 开放角色包", &["soulrig"])
                .set_file_name(default_name)
                .save_file()
            {
                self.set_banner(BannerTone::Info, "正在导出 .soulrig 开放包…");
                self.send_bg(BgRequest::ExportSoulrigToFile {
                    origin: origin.to_owned(),
                    project_id: project_id.clone(),
                    dest,
                });
            }
        }
        if export_psd {
            let default_name = format!("{project_id}.psd");
            if let Some(dest) = rfd::FileDialog::new()
                .add_filter("Cubism 标准 PSD", &["psd"])
                .set_file_name(default_name)
                .save_file()
            {
                self.set_banner(BannerTone::Info, "正在导出 Cubism 标准分层 .psd…");
                self.send_bg(BgRequest::ExportPsdToFile {
                    origin: origin.to_owned(),
                    project_id: project_id.clone(),
                    dest,
                });
            }
        }
        if export_gif {
            let motion = GIF_MOTION_OPTIONS[self.gif_motion_idx.min(GIF_MOTION_OPTIONS.len() - 1)].0;
            self.set_banner(
                BannerTone::Info,
                format!("正在后台渲染循环动画 GIF（预设 {motion}）并收录作品图库…"),
            );
            self.send_bg(BgRequest::ExportGif {
                origin: origin.to_owned(),
                project_id: project_id.clone(),
                motion: motion.to_owned(),
            });
        }
        if let Some(plugin_id) = export_plugin_id {
            self.set_banner(
                BannerTone::Info,
                format!("正在运行导出器插件「{plugin_id}」…"),
            );
            self.send_bg(BgRequest::ExportPlugin {
                origin: origin.to_owned(),
                project_id,
                plugin_id,
            });
        }
    }
}

// ============================================================================
// 后台 HTTP 工作线程与本机 TTS 客户端
// ============================================================================

fn rig_bg_worker_loop(
    rx: mpsc::Receiver<BgRequest>,
    tx: mpsc::Sender<BgReply>,
    credentials: Arc<dyn CredentialProvider>,
) {
    let client = match Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(90))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };

    while let Ok(req) = rx.recv() {
        let reply = execute_bg_request(&client, &credentials, req);
        if tx.send(reply).is_err() {
            break;
        }
    }
}

fn validate_loopback_origin(origin: &str) -> Result<String, String> {
    let parsed = Url::parse(origin.trim()).map_err(|_| "无效的 Core API 地址。".to_owned())?;
    let host = parsed.host_str().unwrap_or_default();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let loopback = host.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false);
    if !loopback
        || !matches!(parsed.scheme(), "http" | "https")
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(
            "Core API 地址必须使用数字形式的本机回环 IP 和 HTTP(S)，且不能包含路径、查询参数或内嵌凭据。"
                .to_owned(),
        );
    }
    Ok(origin.trim().trim_end_matches('/').to_owned())
}

fn require_bearer_token(
    credentials: &Arc<dyn CredentialProvider>,
) -> Result<Zeroizing<String>, String> {
    credentials
        .pairing_token()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "尚未配置 Core 配对码（请在顶部连接设置中填入或等待系统凭据加载）。".to_owned()
        })
}

fn read_and_validate_psd_for_upload(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|err| format!("无法访问 PSD 文件：{err}"))?;
    if !meta.is_file() {
        return Err("所选路径不是普通 PSD 文件，无法导入。".to_owned());
    }
    if meta.len() == 0 {
        return Err("所选 PSD 文件为空，无法导入。".to_owned());
    }
    if meta.len() > MAX_PSD_UPLOAD_BYTES {
        return Err("所选 PSD 文件超过 32 MiB 导入上限。".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|err| format!("读取 PSD 文件失败：{err}"))?;
    if bytes.is_empty() {
        return Err("所选 PSD 文件为空，无法导入。".to_owned());
    }
    if bytes.len() as u64 > MAX_PSD_UPLOAD_BYTES {
        return Err("所选 PSD 文件超过 32 MiB 导入上限。".to_owned());
    }
    if bytes.len() < 4 || &bytes[..4] != b"8BPS" {
        return Err("所选文件不是有效的 Photoshop PSD（缺少 8BPS 文件头）。".to_owned());
    }
    Ok(bytes)
}

fn read_and_validate_image_for_decompose(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|err| format!("无法访问图片文件：{err}"))?;
    if !meta.is_file() {
        return Err("所选路径不是普通图片文件，无法执行单图拆层。".to_owned());
    }
    if meta.len() == 0 {
        return Err("所选图片文件为空，无法执行单图拆层。".to_owned());
    }
    if meta.len() > MAX_DECOMPOSE_IMAGE_UPLOAD_BYTES {
        return Err("所选图片文件超过 24 MiB 上传上限。".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|err| format!("读取图片文件失败：{err}"))?;
    if bytes.is_empty() {
        return Err("所选图片文件为空，无法执行单图拆层。".to_owned());
    }
    if bytes.len() as u64 > MAX_DECOMPOSE_IMAGE_UPLOAD_BYTES {
        return Err("所选图片文件超过 24 MiB 上传上限。".to_owned());
    }
    let is_png = bytes.len() >= 4 && bytes[..4] == [0x89, 0x50, 0x4E, 0x47];
    let is_jpeg = bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF];
    let is_webp = bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    if !(is_png || is_jpeg || is_webp) {
        return Err(
            "所选文件不是有效的 PNG / JPEG / WebP 图片（文件头魔数校验未通过）。".to_owned(),
        );
    }
    Ok(bytes)
}

fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<u64, String> {
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "无效的导出目标路径。".to_owned())?;
    let staging = dest.with_file_name(format!("{file_name}.{}.part", Uuid::new_v4().simple()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&staging)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("写入临时文件失败：{err}"));
    }
    if dest.exists() {
        if let Err(err) = std::fs::remove_file(dest) {
            let _ = std::fs::remove_file(&staging);
            return Err(format!("覆盖旧导出文件失败：{err}"));
        }
    }
    if let Err(err) = std::fs::rename(&staging, dest) {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("原子落盘重命名失败：{err}"));
    }
    Ok(bytes.len() as u64)
}

fn path_seg(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn extract_error_message(status: u16, body_text: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body_text) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return format!("HTTP {status}：{msg}");
        }
    }
    if body_text.trim().is_empty() {
        format!("Core 返回 HTTP {status}")
    } else {
        format!("HTTP {status}：{}", truncate_chars(body_text.trim(), 120))
    }
}

fn send_json_api(
    client: &Client,
    credentials: &Arc<dyn CredentialProvider>,
    origin: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    send_json_api_with_timeout(client, credentials, origin, method, path, body, None)
}

fn send_json_api_with_timeout(
    client: &Client,
    credentials: &Arc<dyn CredentialProvider>,
    origin: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
    timeout_override: Option<Duration>,
) -> Result<Value, String> {
    let base = validate_loopback_origin(origin)?;
    let token = require_bearer_token(credentials)?;
    let url = format!("{base}{path}");
    let mut builder = client
        .request(method, &url)
        .bearer_auth(token.as_str())
        .header("x-request-id", Uuid::new_v4().to_string());
    if let Some(timeout) = timeout_override {
        builder = builder.timeout(timeout);
    }
    if let Some(payload) = body {
        builder = builder.json(&payload);
    }
    let response = builder.send().map_err(|e| {
        if e.is_timeout() {
            match timeout_override {
                Some(t) => format!("Core 请求超时（{} 秒）", t.as_secs()),
                None => "Core 请求超时".to_owned(),
            }
        } else if e.is_connect() {
            "无法连接 Core 服务，请确认 studio-server 正在运行".to_owned()
        } else {
            format!("网络请求失败：{e}")
        }
    })?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .map_err(|e| format!("读取 Core 响应失败：{e}"))?;
    if !(200..300).contains(&status) {
        return Err(extract_error_message(status, &text));
    }
    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("Core 返回无效 JSON：{e}"))?;
    Ok(val.get("data").cloned().unwrap_or(val))
}

fn download_binary_api(
    client: &Client,
    credentials: &Arc<dyn CredentialProvider>,
    origin: &str,
    path: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    let base = validate_loopback_origin(origin)?;
    let token = require_bearer_token(credentials)?;
    let url = format!("{base}{path}");
    let response = client
        .get(&url)
        .bearer_auth(token.as_str())
        .header("x-request-id", Uuid::new_v4().to_string())
        .send()
        .map_err(|e| {
            if e.is_timeout() {
                "下载超时".to_owned()
            } else if e.is_connect() {
                "无法连接 Core 服务".to_owned()
            } else {
                format!("下载请求失败：{e}")
            }
        })?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let text = response.text().unwrap_or_default();
        return Err(extract_error_message(status, &text));
    }
    let mut out = Vec::new();
    response
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| format!("读取二进制载荷失败：{e}"))?;
    if out.is_empty() || out.len() as u64 > max_bytes {
        return Err("返回文件为空或超出大小安全上限。".to_owned());
    }
    Ok(out)
}

fn execute_bg_request(
    client: &Client,
    credentials: &Arc<dyn CredentialProvider>,
    req: BgRequest,
) -> BgReply {
    match req {
        BgRequest::ListProjects { origin } => {
            let res = send_json_api(client, credentials, &origin, Method::GET, "/api/v1/rigs", None)
                .and_then(parse_projects_list);
            BgReply::ProjectsLoaded(res)
        }
        BgRequest::ListPlugins { origin } => {
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::GET,
                "/api/v1/rig-plugins",
                None,
            )
            .and_then(parse_plugins_list);
            BgReply::PluginsLoaded(res)
        }
        BgRequest::ReloadPlugins { origin } => {
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                "/api/v1/rig-plugins/reload",
                Some(json!({})),
            )
            .and_then(parse_plugins_reload);
            BgReply::PluginsReloaded(res)
        }
        BgRequest::TogglePlugin {
            origin,
            plugin_id,
            enabled,
        } => {
            let path = format!("/api/v1/rig-plugins/{}/toggle", path_seg(&plugin_id));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                &path,
                Some(json!({ "enabled": enabled })),
            )
            .and_then(parse_plugin_toggle);
            BgReply::PluginToggled(res)
        }
        BgRequest::CreateDemo { origin, name } => {
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                "/api/v1/rigs/demo",
                Some(json!({ "name": name })),
            )
            .and_then(parse_project_detail);
            BgReply::ProjectCreated {
                label: "新建砚青演示角色",
                result: res,
            }
        }
        BgRequest::ImportPsd { origin, name, path } => {
            let res = read_and_validate_psd_for_upload(&path).and_then(|psd_bytes| {
                let b64 = encode_base64_standard(&psd_bytes);
                send_json_api(
                    client,
                    credentials,
                    &origin,
                    Method::POST,
                    "/api/v1/rigs/import-psd",
                    Some(json!({ "name": name, "psdBase64": b64 })),
                )
                .and_then(parse_project_detail)
            });
            BgReply::ProjectCreated {
                label: "导入分层 PSD",
                result: res,
            }
        }
        BgRequest::LoadSoulrig { origin, project_id } => {
            let path = format!("/api/v1/rigs/{}/export/soulrig", path_seg(&project_id));
            let res = download_binary_api(
                client,
                credentials,
                &origin,
                &path,
                MAX_SOULRIG_DOWNLOAD_BYTES,
            )
            .and_then(|bytes| {
                read_soulrig_bytes(&bytes).map_err(|e| format!("解析 .soulrig 容器失败：{e}"))
            });
            BgReply::SoulrigLoaded {
                project_id,
                result: res,
            }
        }
        BgRequest::AutoRig { origin, project_id } => {
            let path = format!("/api/v1/rigs/{}/auto-rig", path_seg(&project_id));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                &path,
                Some(json!({})),
            )
            .and_then(parse_project_detail);
            BgReply::AutoRigFinished {
                project_id,
                result: res,
            }
        }
        BgRequest::UpdateLayer {
            origin,
            project_id,
            layer_id,
            semantic,
            side,
            visible,
        } => {
            let path = format!(
                "/api/v1/rigs/{}/layers/{}",
                path_seg(&project_id),
                path_seg(&layer_id)
            );
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::PUT,
                &path,
                Some(json!({
                    "semantic": semantic,
                    "side": side,
                    "visible": visible,
                })),
            )
            .and_then(parse_project_detail);
            BgReply::LayerUpdated(res)
        }
        BgRequest::SaveParameters {
            origin,
            project_id,
            values,
        } => {
            let path = format!("/api/v1/rigs/{}/parameters", path_seg(&project_id));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::PUT,
                &path,
                Some(json!({ "values": values })),
            )
            .and_then(parse_project_detail);
            BgReply::ParametersSaved(res)
        }
        BgRequest::SavePhysics {
            origin,
            project_id,
            group_id,
            stiffness,
            damping,
            wind,
            gravity,
        } => {
            let path = format!("/api/v1/rigs/{}/physics", path_seg(&project_id));
            let mut body = serde_json::Map::new();
            if let Some(gid) = group_id {
                body.insert("groupId".to_owned(), json!(gid));
            }
            body.insert("stiffness".to_owned(), json!(stiffness));
            body.insert("damping".to_owned(), json!(damping));
            body.insert("wind".to_owned(), json!(wind));
            body.insert("gravity".to_owned(), json!(gravity));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::PUT,
                &path,
                Some(Value::Object(body)),
            )
            .and_then(parse_project_detail);
            BgReply::PhysicsSaved(res)
        }
        BgRequest::ExportSoulrigToFile {
            origin,
            project_id,
            dest,
        } => {
            let path = format!("/api/v1/rigs/{}/export/soulrig", path_seg(&project_id));
            let res = download_binary_api(
                client,
                credentials,
                &origin,
                &path,
                MAX_SOULRIG_DOWNLOAD_BYTES,
            )
            .and_then(|bytes| write_bytes_atomic(&dest, &bytes));
            BgReply::FileExported {
                kind: ".soulrig",
                dest,
                result: res,
            }
        }
        BgRequest::ExportPsdToFile {
            origin,
            project_id,
            dest,
        } => {
            let path = format!("/api/v1/rigs/{}/export/psd", path_seg(&project_id));
            let res = download_binary_api(
                client,
                credentials,
                &origin,
                &path,
                MAX_SOULRIG_DOWNLOAD_BYTES,
            )
            .and_then(|bytes| write_bytes_atomic(&dest, &bytes));
            BgReply::FileExported {
                kind: ".psd",
                dest,
                result: res,
            }
        }
        BgRequest::ExportGif {
            origin,
            project_id,
            motion,
        } => {
            let path = format!("/api/v1/rigs/{}/export/gif", path_seg(&project_id));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                &path,
                Some(json!({
                    "motion": motion,
                    "width": 360,
                    "height": 440,
                    "fps": 12,
                    "frames": 24,
                    "saveToGallery": true,
                })),
            )
            .and_then(parse_export_gif);
            BgReply::GifExported(res)
        }
        BgRequest::ExportPlugin {
            origin,
            project_id,
            plugin_id,
        } => {
            let path = format!(
                "/api/v1/rigs/{}/export/plugin/{}",
                path_seg(&project_id),
                path_seg(&plugin_id)
            );
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                &path,
                Some(json!({})),
            )
            .and_then(parse_export_plugin);
            BgReply::PluginExported(res)
        }
        BgRequest::ExportMicroRig {
            origin,
            project_id,
            output_dir,
            decontaminate_edges,
        } => {
            let path = format!("/api/v1/rigs/{}/export/microrig", path_seg(&project_id));
            let mut body = serde_json::Map::new();
            body.insert("decontaminateEdges".to_owned(), json!(decontaminate_edges));
            if let Some(dir) = output_dir {
                body.insert("outputDir".to_owned(), json!(dir.to_string_lossy()));
            }
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                &path,
                Some(Value::Object(body)),
            )
            .and_then(|val| {
                serde_json::from_value::<MicroRigExportReceiptDto>(val)
                    .map_err(|e| format!("解析 .microrig 导出回执失败：{e}"))
            });
            BgReply::MicroRigExported(res)
        }
        BgRequest::AvLoopSubmitI2v {
            origin,
            profile_id,
            model,
            prompt,
            frame_job_id,
            frame_asset_id,
            duration_seconds,
            fps,
        } => {
            let mut body = serde_json::Map::new();
            body.insert("profileId".to_owned(), json!(profile_id));
            if let Some(m) = model {
                body.insert("model".to_owned(), json!(m));
            }
            body.insert("prompt".to_owned(), json!(prompt));
            body.insert("frameJobId".to_owned(), json!(frame_job_id));
            body.insert("frameAssetId".to_owned(), json!(frame_asset_id));
            body.insert("durationSeconds".to_owned(), json!(duration_seconds));
            body.insert("fps".to_owned(), json!(fps));
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                "/api/v1/rigs/avloop/submit-i2v",
                Some(Value::Object(body)),
            )
            .map(|val| {
                val.get("jobId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("queued")
                    .to_owned()
            });
            BgReply::AvLoopI2vSubmitted(res)
        }
        BgRequest::AvLoopPack {
            origin,
            name,
            source_video_path,
            png_sequence_dir,
            portrait_path,
            rig_id,
            key_color_hex,
            fps,
            duration_seconds,
            push_to_stage,
            target_stage_dir,
        } => {
            let mut body = serde_json::Map::new();
            body.insert("name".to_owned(), json!(name));
            body.insert("fps".to_owned(), json!(fps));
            body.insert("durationSeconds".to_owned(), json!(duration_seconds));
            body.insert("pushToStage".to_owned(), json!(push_to_stage));
            if let Some(vp) = source_video_path {
                body.insert("sourceVideoPath".to_owned(), json!(vp.to_string_lossy()));
            }
            if let Some(sd) = png_sequence_dir {
                body.insert("pngSequenceDir".to_owned(), json!(sd.to_string_lossy()));
            }
            if let Some(pp) = portrait_path {
                body.insert("portraitPath".to_owned(), json!(pp.to_string_lossy()));
            }
            if let Some(rid) = rig_id {
                body.insert("rigId".to_owned(), json!(rid));
            }
            if let Some(kh) = key_color_hex {
                body.insert("keyColorHex".to_owned(), json!(kh));
            }
            if let Some(td) = target_stage_dir {
                body.insert("targetStageDir".to_owned(), json!(td.to_string_lossy()));
            }
            let res = send_json_api_with_timeout(
                client,
                credentials,
                &origin,
                Method::POST,
                "/api/v1/rigs/avloop/pack",
                Some(Value::Object(body)),
                Some(Duration::from_secs(180)),
            )
            .and_then(parse_avloop_pack_result);
            BgReply::AvLoopPacked(res)
        }
        BgRequest::AvLoopPushStage {
            origin,
            bundle_dir,
            target_stage_dir,
        } => {
            let mut body = serde_json::Map::new();
            body.insert("bundleDir".to_owned(), json!(bundle_dir.to_string_lossy()));
            if let Some(td) = target_stage_dir {
                body.insert("targetStageDir".to_owned(), json!(td.to_string_lossy()));
            }
            let res = send_json_api(
                client,
                credentials,
                &origin,
                Method::POST,
                "/api/v1/rigs/avloop/push-stage",
                Some(Value::Object(body)),
            )
            .and_then(|val| {
                serde_json::from_value::<AvLoopStagePushReceiptDto>(val)
                    .map_err(|e| format!("解析舞台推送回执失败：{e}"))
            });
            BgReply::AvLoopStagePushed(res)
        }
    }
}

/// 独立短命线程（`studio-rig-decompose`）专用单图一键拆层执行器：
/// 拥有独立 HTTP Client（最长 480s 超时），完全不阻塞单串行 `studio-rig-worker` 队列。
#[allow(clippy::too_many_arguments)]
fn execute_decompose_image_request(
    credentials: &Arc<dyn CredentialProvider>,
    origin: &str,
    name: &str,
    path: &Path,
    mode: &str,
    target_max_dim: u32,
    profile_id: Option<&str>,
    model: Option<&str>,
    decomposer_plugin_id: Option<&str>,
) -> BgReply {
    let res = read_and_validate_image_for_decompose(path).and_then(|img_bytes| {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(DECOMPOSE_REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| format!("初始化单图拆层 HTTP 客户端失败：{e}"))?;
        let b64 = encode_base64_standard(&img_bytes);
        let mut payload = serde_json::Map::new();
        payload.insert("name".to_owned(), json!(name));
        payload.insert("imageBase64".to_owned(), json!(b64));
        payload.insert("mode".to_owned(), json!(mode));
        payload.insert("targetMaxDim".to_owned(), json!(target_max_dim));
        if let Some(pid) = profile_id.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("profileId".to_owned(), json!(pid));
        }
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("model".to_owned(), json!(m));
        }
        if let Some(plg) = decomposer_plugin_id.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("decomposerPluginId".to_owned(), json!(plg));
        }
        send_json_api_with_timeout(
            &client,
            credentials,
            origin,
            Method::POST,
            "/api/v1/rigs/decompose-image",
            Some(Value::Object(payload)),
            Some(Duration::from_secs(DECOMPOSE_REQUEST_TIMEOUT_SECS)),
        )
        .and_then(parse_decompose_result)
    });
    match res {
        Ok((project, report)) => BgReply::DecomposeCompleted { project, report },
        Err(err) => BgReply::DecomposeFailed(err),
    }
}

fn fetch_local_yanqing_tts(text: &str) -> Result<(AudioBuffer, Vec<f32>), String> {
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("初始化 TTS 客户端失败：{e}"))?;

    let resp = client
        .post(LOCAL_TTS_ENDPOINT)
        .json(&json!({
            "model": "tts-1",
            "voice": "yanqing",
            "input": text,
            "response_format": "wav",
        }))
        .send()
        .map_err(|e| {
            if e.is_timeout() {
                "本机 TTS 127.0.0.1:8899 响应超时（30s）".to_owned()
            } else if e.is_connect() {
                "无法连接本机 TTS 127.0.0.1:8899（服务可能未启动）".to_owned()
            } else {
                format!("请求本机 TTS 失败：{e}")
            }
        })?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp.text().unwrap_or_default();
        return Err(extract_error_message(status, &body));
    }
    let mut wav_bytes = Vec::new();
    resp.take(MAX_TTS_WAV_BYTES.saturating_add(1))
        .read_to_end(&mut wav_bytes)
        .map_err(|e| format!("读取 WAV 音频失败：{e}"))?;
    if wav_bytes.is_empty() || wav_bytes.len() as u64 > MAX_TTS_WAV_BYTES {
        return Err("TTS 返回的 WAV 数据为空或超出大小限制。".to_owned());
    }
    decode_wav_to_buffer_and_mono(&wav_bytes)
}

/// 纯 Rust 解码 WAV 字节为 48kHz 立体声 `AudioBuffer` 与单声道 `f32` PCM 序列（供口型 RMS 驱动）。
pub fn decode_wav_to_buffer_and_mono(wav_bytes: &[u8]) -> Result<(AudioBuffer, Vec<f32>), String> {
    let buf = decode_wav_pcm(wav_bytes)?;
    let frames = buf.frame_count();
    if frames == 0 {
        return Err("WAV 音频不含任何采样帧（0 帧空音频）。".to_owned());
    }
    let mut mono = Vec::with_capacity(frames);
    for chunk in buf.samples.chunks_exact(2) {
        mono.push((chunk[0] + chunk[1]) * 0.5);
    }
    if mono.is_empty() {
        return Err("WAV 音频解码后为空采样序列。".to_owned());
    }
    Ok((buf, mono))
}

/// 生成一段用于离线口型联调的模拟语流 PCM `f32`（多音节起落 + 句间自然停顿）。
pub fn synthesize_simulated_speech_pcm(sample_rate: u32, duration_sec: f32) -> Vec<f32> {
    let sr = sample_rate.max(8_000) as f32;
    let total = (sr * duration_sec.clamp(0.5, 10.0)).round() as usize;
    let mut out = Vec::with_capacity(total);
    // 音节区间 (开始秒, 结束秒, 峰值幅度)
    const SYLLABLES: [(f32, f32, f32); 11] = [
        (0.08, 0.30, 0.42),
        (0.34, 0.58, 0.55),
        (0.68, 0.90, 0.36),
        (0.95, 1.18, 0.62),
        (1.24, 1.48, 0.48),
        (1.66, 1.90, 0.58),
        (1.96, 2.18, 0.44),
        (2.24, 2.52, 0.65),
        (2.58, 2.82, 0.50),
        (2.88, 3.16, 0.56),
        (3.22, 3.46, 0.38),
    ];
    for i in 0..total {
        let t = i as f32 / sr;
        let mut env = 0.0_f32;
        for &(s, e, amp) in &SYLLABLES {
            if t >= s && t <= e {
                let u = (t - s) / (e - s).max(1e-4);
                let shape = (u * std::f32::consts::PI).sin().powf(0.8);
                env = env.max(shape * amp);
            }
        }
        let carrier = (TAU * 235.0 * t).sin() * 0.65 + (TAU * 470.0 * t).sin() * 0.35;
        out.push((carrier * env).clamp(-1.0, 1.0));
    }
    out
}

// ============================================================================
// JSON 响应解析 helper（严格兼容 rig_routes.rs 字段）
// ============================================================================

pub fn parse_projects_list(data: Value) -> Result<Vec<RigProjectSummaryDto>, String> {
    if let Some(arr) = data.get("projects") {
        return serde_json::from_value(arr.clone())
            .map_err(|e| format!("解析工程列表失败：{e}"));
    }
    if let Some(arr) = data.get("rigs") {
        return serde_json::from_value(arr.clone())
            .map_err(|e| format!("解析工程列表失败：{e}"));
    }
    if data.is_array() {
        return serde_json::from_value(data).map_err(|e| format!("解析工程列表失败：{e}"));
    }
    Ok(Vec::new())
}

pub fn parse_project_detail(data: Value) -> Result<RigProjectDetailDto, String> {
    let inner = data.get("project").cloned().unwrap_or(data);
    serde_json::from_value(inner).map_err(|e| format!("解析工程详情失败：{e}"))
}

pub fn parse_microrig_build_result(
    data: Value,
) -> Result<(RigProjectDetailDto, MicroRigExportReceiptDto), String> {
    let project_val = data
        .get("project")
        .cloned()
        .ok_or_else(|| "响应缺少 project 字段".to_owned())?;
    let receipt_val = data
        .get("receipt")
        .cloned()
        .ok_or_else(|| "响应缺少 receipt 字段".to_owned())?;
    let project: RigProjectDetailDto =
        serde_json::from_value(project_val).map_err(|e| format!("解析微动工程失败：{e}"))?;
    let receipt: MicroRigExportReceiptDto =
        serde_json::from_value(receipt_val).map_err(|e| format!("解析 .microrig 报告失败：{e}"))?;
    Ok((project, receipt))
}

pub fn parse_avloop_pack_result(
    data: Value,
) -> Result<(AvLoopPackReceiptDto, Option<AvLoopStagePushReceiptDto>), String> {
    let pack_val = data
        .get("pack")
        .cloned()
        .ok_or_else(|| "响应缺少 pack 字段".to_owned())?;
    let pack: AvLoopPackReceiptDto =
        serde_json::from_value(pack_val).map_err(|e| format!("解析 .avloop 清单失败：{e}"))?;
    let push = match data.get("stagePush").filter(|v| !v.is_null()) {
        Some(v) => Some(
            serde_json::from_value::<AvLoopStagePushReceiptDto>(v.clone())
                .map_err(|e| format!("解析舞台推送回执失败：{e}"))?,
        ),
        None => None,
    };
    Ok((pack, push))
}

pub fn parse_plugins_list(data: Value) -> Result<(String, Vec<RigPluginItemDto>), String> {
    let dir = data
        .get("pluginsDir")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let list_val = data
        .get("plugins")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let plugins: Vec<RigPluginItemDto> =
        serde_json::from_value(list_val).map_err(|e| format!("解析插件列表失败：{e}"))?;
    Ok((dir, plugins))
}

pub fn parse_plugins_reload(
    data: Value,
) -> Result<(RigPluginReloadReportDto, Vec<RigPluginItemDto>), String> {
    let report: RigPluginReloadReportDto = data
        .get("report")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("解析热重载报告失败：{e}"))?
        .unwrap_or_default();
    let list_val = data
        .get("plugins")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let plugins: Vec<RigPluginItemDto> =
        serde_json::from_value(list_val).map_err(|e| format!("解析重载后插件列表失败：{e}"))?;
    Ok((report, plugins))
}

pub fn parse_plugin_toggle(data: Value) -> Result<RigPluginItemDto, String> {
    let inner = data.get("plugin").cloned().unwrap_or(data);
    serde_json::from_value(inner).map_err(|e| format!("解析插件状态失败：{e}"))
}

pub fn parse_export_gif(data: Value) -> Result<ExportGifResultDto, String> {
    serde_json::from_value(data).map_err(|e| format!("解析 GIF 导出响应失败：{e}"))
}

pub fn parse_export_plugin(data: Value) -> Result<ExportPluginOutcomeDto, String> {
    let inner = data.get("outcome").cloned().unwrap_or(data);
    serde_json::from_value(inner).map_err(|e| format!("解析导出器插件结果失败：{e}"))
}

pub fn parse_decompose_result(
    data: Value,
) -> Result<(RigProjectDetailDto, DecomposeReportDto), String> {
    let project_val = data
        .get("project")
        .cloned()
        .ok_or_else(|| "解析拆层结果失败：响应缺少 project 字段".to_owned())?;
    let project: RigProjectDetailDto =
        serde_json::from_value(project_val).map_err(|e| format!("解析拆层工程详情失败：{e}"))?;
    let report: DecomposeReportDto = data
        .get("decomposeReport")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("解析拆层质量报告失败：{e}"))?
        .unwrap_or_default();
    Ok((project, report))
}

// ============================================================================
// 月光液态玻璃绘制小助手（零 emoji、零豆腐方块）
// ============================================================================

fn draw_industrial_v3_ready_plates_card(ui: &mut egui::Ui, in_flight: bool, is_v4: bool) {
    let accent = if in_flight {
        theme::WARN
    } else if is_v4 {
        theme::LAVENDER
    } else {
        RIG_MINT
    };
    let title = if is_v4 {
        "SoulRig v4 · 60-80层球形关节与手势产线"
    } else {
        "SoulRig v3 · 5 底板工业产线"
    };
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(15, 24, 44, 152))
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 105),
        ))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .size(theme::text::MICRO)
                        .strong()
                        .color(accent),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    draw_tiny_tag(ui, if in_flight { "生成中" } else { "就绪" }, accent);
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                for (_, short_name, tip) in INDUSTRIAL_V3_PLATES_META {
                    draw_plate_status_chip(ui, short_name, accent, tip);
                }
            });
        });
}

fn draw_plate_status_chip(ui: &mut egui::Ui, label: &str, tint: Color32, hover: &str) {
    let resp = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 24))
        .corner_radius(CornerRadius::same(6))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 90),
        ))
        .inner_margin(Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (dot_r, _) = ui.allocate_exact_size(vec2(5.0, 5.0), Sense::hover());
                ui.painter().circle_filled(dot_r.center(), 2.5, tint);
                ui.label(RichText::new(label).size(9.5).color(theme::INK));
            });
        })
        .response;
    resp.on_hover_text(hover);
}

fn draw_decompose_report_box(
    ui: &mut egui::Ui,
    report: &DecomposeReportDto,
    expanded: bool,
    toggle_expand: &mut bool,
) {
    let border_tint = if report.warnings.is_empty() {
        RIG_MINT
    } else {
        theme::WARN
    };
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(18, 30, 48, 158))
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(
                border_tint.r(),
                border_tint.g(),
                border_tint.b(),
                120,
            ),
        ))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("单图拆层质量报告")
                        .size(theme::text::MICRO)
                        .strong()
                        .color(RIG_MINT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn_label = if expanded { "收起" } else { "展开" };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(btn_label).size(10.0).color(theme::DIM),
                            )
                            .fill(theme::GLASS_LO)
                            .corner_radius(CornerRadius::same(5))
                            .min_size(vec2(34.0, 18.0)),
                        )
                        .clicked()
                    {
                        *toggle_expand = true;
                    }
                });
            });

            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                ui.label(
                    RichText::new(format!(
                        "{} 层 · {}x{} · {}",
                        report.layer_count,
                        report.width,
                        report.height,
                        decompose_mode_label(&report.mode),
                    ))
                    .size(10.5)
                    .color(theme::INK),
                );
                if report.had_transparent_bg {
                    draw_tiny_tag(ui, "原图透明底", RIG_MINT);
                } else {
                    draw_tiny_tag(ui, "自动软抠图", theme::ACCENT);
                }
            });

            // 工业 v3/v4 5 底板紧凑状态胶囊条（无论收起/展开都一目了然）
            let has_v3_plates = report.mode == "industrial_v3"
                || report.mode == "industrial_v4"
                || report.aux_reports.iter().any(|a| {
                    INDUSTRIAL_V3_PLATES_META
                        .iter()
                        .any(|(slot, _, _)| *slot == a.slot)
                });
            if has_v3_plates {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                    for (slot, short_name, desc) in INDUSTRIAL_V3_PLATES_META {
                        if let Some(aux) = report.aux_reports.iter().find(|a| a.slot == slot) {
                            let (_, tint) = decompose_source_badge(&aux.source);
                            let ncc = if aux.ncc_score.is_finite() {
                                aux.ncc_score
                            } else {
                                0.0
                            };
                            let tip = format!(
                                "{desc}\n评分/NCC: {ncc:.3} | dx {:+.1} dy {:+.1}\n{}",
                                aux.dx, aux.dy, aux.note
                            );
                            draw_plate_status_chip(ui, short_name, tint, &tip);
                        } else {
                            draw_plate_status_chip(ui, short_name, theme::FAINT, desc);
                        }
                    }
                });
            }

            if !expanded {
                ui.add_space(2.0);
                let warn_text = if report.warnings.is_empty() {
                    String::new()
                } else {
                    format!(" · {} 条提示", report.warnings.len())
                };
                ui.label(
                    RichText::new(format!(
                        "云端命中 {} / 回退 {} · {} 路配准{}",
                        report.cloud_hits,
                        report.cloud_fallbacks,
                        report.aux_reports.len(),
                        warn_text
                    ))
                    .size(10.0)
                    .color(theme::FAINT),
                );
                return;
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                draw_tiny_tag(
                    ui,
                    &format!("云端命中 {}", report.cloud_hits),
                    if report.cloud_hits > 0 {
                        RIG_MINT
                    } else {
                        theme::DIM
                    },
                );
                draw_tiny_tag(
                    ui,
                    &format!("本地回退 {}", report.cloud_fallbacks),
                    if report.cloud_fallbacks > 0 {
                        theme::WARN
                    } else {
                        theme::DIM
                    },
                );
            });

            let profile_txt = report
                .cloud_profile_used
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let model_txt = report
                .cloud_model_used
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if profile_txt.is_some() || model_txt.is_some() {
                let full_channel = match (profile_txt, model_txt) {
                    (Some(p), Some(m)) => format!("云端通道：{p} / {m}"),
                    (Some(p), None) => format!("云端通道：{p}"),
                    (None, Some(m)) => format!("云端模型：{m}"),
                    (None, None) => String::new(),
                };
                ui.add_space(2.0);
                ui.label(
                    RichText::new(truncate_chars(&full_channel, 34))
                        .size(10.0)
                        .color(theme::FAINT),
                )
                .on_hover_text(full_channel);
            }

            if !report.aux_reports.is_empty() {
                ui.add_space(4.0);
                for aux in &report.aux_reports {
                    let (src_label, src_col) = decompose_source_badge(&aux.source);
                    let dx = if aux.dx.is_finite() { aux.dx } else { 0.0 };
                    let dy = if aux.dy.is_finite() { aux.dy } else { 0.0 };
                    let scale = if aux.scale.is_finite() { aux.scale } else { 1.0 };
                    let ncc = if aux.ncc_score.is_finite() {
                        aux.ncc_score
                    } else {
                        0.0
                    };
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(12, 16, 36, 135))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(decompose_slot_label(&aux.slot))
                                        .size(10.5)
                                        .strong()
                                        .color(theme::INK),
                                )
                                .on_hover_text(&aux.slot);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        draw_tiny_tag(ui, src_label, src_col);
                                    },
                                );
                            });
                            let metric_col = if aux.source == "cloud_rejected_fallback" {
                                theme::WARN
                            } else {
                                theme::DIM
                            };
                            ui.label(
                                RichText::new(format!(
                                    "dx {:+.1}  dy {:+.1}  缩放 {:.3}  NCC {:.2}",
                                    dx, dy, scale, ncc
                                ))
                                .size(10.0)
                                .color(metric_col),
                            );
                            let note = aux.note.trim();
                            if !note.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(truncate_chars(note, 42))
                                            .size(9.5)
                                            .color(theme::FAINT),
                                    )
                                    .wrap(),
                                )
                                .on_hover_text(note);
                            }
                        });
                    ui.add_space(3.0);
                }
            }

            if !report.warnings.is_empty() {
                ui.add_space(3.0);
                ui.label(
                    RichText::new(format!("拆层提示 ({})", report.warnings.len()))
                        .size(10.0)
                        .strong()
                        .color(theme::WARN),
                );
                for warn in &report.warnings {
                    let text = warn.trim();
                    if !text.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("- {text}"))
                                    .size(10.0)
                                    .color(theme::WARN),
                            )
                            .wrap(),
                        );
                    }
                }
            }
        });
}

fn paint_stage_backdrop(painter: &egui::Painter, rect: Rect, kind: StageBackdrop) {
    let radius = CornerRadius::same(theme::RADIUS_CARD);
    match kind {
        StageBackdrop::ObsidianDark => {
            // 严苛深黑验边底 #080B12：零辉光干扰，专用于一眼暴露半透明白边残留
            painter.rect_filled(rect, radius, Color32::from_rgb(0x08, 0x0B, 0x12));
        }
        StageBackdrop::XuanPaper => {
            // 温润宣纸验边底 #F4F1EA：模拟浅色书房宣纸观感，检验深浅双底兼容性
            painter.rect_filled(rect, radius, Color32::from_rgb(0xF4, 0xF1, 0xEA));
        }
        StageBackdrop::MoonNight => {
            // Moonlight Obsidian 深黑曜石多层月光曜石画框底
            painter.rect_filled(rect, radius, Color32::from_rgb(10, 12, 28));
            theme::paint_glow(
                painter,
                rect,
                0.50,
                0.32,
                0.62,
                Color32::from_rgba_unmultiplied(88, 126, 206, 46),
            );
            theme::paint_glow(
                painter,
                rect,
                0.50,
                0.78,
                0.52,
                Color32::from_rgba_unmultiplied(132, 224, 214, 28),
            );
            theme::paint_glow(
                painter,
                rect,
                0.18,
                0.18,
                0.34,
                Color32::from_rgba_unmultiplied(185, 164, 245, 22),
            );
            // 工业取景框冷银右侧双角标线（避让左上胶囊与左下提示，零侵入干扰角色主体）
            if rect.width() > 96.0 && rect.height() > 96.0 {
                let inset = 12.0_f32;
                let arm = 12.0_f32;
                let st = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(186, 214, 232, 68));
                let r = rect.right() - inset;
                let t = rect.top() + inset;
                let b = rect.bottom() - inset;
                painter.line_segment([pos2(r - arm, t), pos2(r, t)], st);
                painter.line_segment([pos2(r, t), pos2(r, t + arm)], st);
                painter.line_segment([pos2(r - arm, b), pos2(r, b)], st);
                painter.line_segment([pos2(r, b - arm), pos2(r, b)], st);
            }
        }
        StageBackdrop::Checkerboard => {
            painter.rect_filled(rect, radius, Color32::from_rgb(36, 40, 56));
            let clipped = painter.with_clip_rect(rect.shrink(1.0));
            let cell = 18.0_f32;
            let light = Color32::from_rgb(50, 55, 76);
            let cols = (rect.width() / cell).ceil() as i32;
            let rows = (rect.height() / cell).ceil() as i32;
            for r in 0..rows {
                for c in 0..cols {
                    if (r + c) % 2 == 0 {
                        let cell_rect = Rect::from_min_size(
                            pos2(rect.left() + c as f32 * cell, rect.top() + r as f32 * cell),
                            vec2(cell, cell),
                        );
                        clipped.rect_filled(cell_rect, 0.0, light);
                    }
                }
            }
        }
    }
}

fn resolve_arm_ik_chains(doc: &SoulRigDocument) -> Vec<IkChainDef> {
    if !doc.ik_chains.is_empty() {
        return doc.ik_chains.clone();
    }
    let find_rot_origin = |id: &str| -> Option<Point2> {
        doc.deformers.iter().find_map(|d| {
            if d.id == id {
                if let DeformerKind::Rotation { rest_origin, .. } = d.kind {
                    return Some(rest_origin);
                }
            }
            None
        })
    };

    let mut chains = Vec::new();
    for (is_left, sh_id, el_id, wr_id, tx_p, ty_p, w_p, sh_p, el_p) in [
        (
            true,
            "deformer_arm_l_shoulder",
            "deformer_arm_l_elbow",
            "deformer_arm_l_wrist",
            PARAM_ARM_L_IK_X,
            PARAM_ARM_L_IK_Y,
            PARAM_ARM_L_IK_WEIGHT,
            PARAM_ARM_L_SHOULDER,
            PARAM_ARM_L_ELBOW,
        ),
        (
            false,
            "deformer_arm_r_shoulder",
            "deformer_arm_r_elbow",
            "deformer_arm_r_wrist",
            PARAM_ARM_R_IK_X,
            PARAM_ARM_R_IK_Y,
            PARAM_ARM_R_IK_WEIGHT,
            PARAM_ARM_R_SHOULDER,
            PARAM_ARM_R_ELBOW,
        ),
    ] {
        if let (Some(sh), Some(el)) = (find_rot_origin(sh_id), find_rot_origin(el_id)) {
            let wrist = find_rot_origin(wr_id).unwrap_or_else(|| {
                let dx = el[0] - sh[0];
                let dy = el[1] - sh[1];
                [el[0] + dx * 0.92, el[1] + dy * 0.92]
            });
            let l1 = (el[0] - sh[0]).hypot(el[1] - sh[1]).max(10.0);
            let l2 = (wrist[0] - el[0]).hypot(wrist[1] - el[1]).max(10.0);
            chains.push(IkChainDef {
                id: if is_left { "ik_arm_l".into() } else { "ik_arm_r".into() },
                name: if is_left {
                    "Left Arm Soft-IK".into()
                } else {
                    "Right Arm Soft-IK".into()
                },
                is_char_left: is_left,
                shoulder_deformer_id: sh_id.into(),
                elbow_deformer_id: el_id.into(),
                rest_shoulder: sh,
                rest_elbow: el,
                rest_wrist: wrist,
                pole_sign: if is_left { 1.0 } else { -1.0 },
                soft_ratio: 0.92,
                target_x_param: tx_p.into(),
                target_y_param: ty_p.into(),
                weight_param: w_p.into(),
                shoulder_param: sh_p.into(),
                elbow_param: el_p.into(),
                workspace_radius: (l1 + l2) * 0.96,
            });
        }
    }

    if chains.is_empty() {
        // 兜底参考双臂工作空间（供旧版 16 层演示工程也能直观预览 Soft-IK 靶心拖拽）
        let cw = doc.canvas.width.max(1) as f32;
        let ch = doc.canvas.height.max(1) as f32;
        for (is_left, sx_ratio, ex_ratio, wx_ratio, tx_p, ty_p, w_p, sh_p, el_p) in [
            (
                true,
                0.62_f32,
                0.68_f32,
                0.71_f32,
                PARAM_ARM_L_IK_X,
                PARAM_ARM_L_IK_Y,
                PARAM_ARM_L_IK_WEIGHT,
                PARAM_ARM_L_SHOULDER,
                PARAM_ARM_L_ELBOW,
            ),
            (
                false,
                0.38_f32,
                0.32_f32,
                0.29_f32,
                PARAM_ARM_R_IK_X,
                PARAM_ARM_R_IK_Y,
                PARAM_ARM_R_IK_WEIGHT,
                PARAM_ARM_R_SHOULDER,
                PARAM_ARM_R_ELBOW,
            ),
        ] {
            let sh = [cw * sx_ratio, ch * 0.56];
            let el = [cw * ex_ratio, ch * 0.70];
            let wr = [cw * wx_ratio, ch * 0.83];
            let l1 = (el[0] - sh[0]).hypot(el[1] - sh[1]).max(10.0);
            let l2 = (wr[0] - el[0]).hypot(wr[1] - el[1]).max(10.0);
            chains.push(IkChainDef {
                id: if is_left { "ik_arm_l".into() } else { "ik_arm_r".into() },
                name: if is_left {
                    "Left Arm Soft-IK".into()
                } else {
                    "Right Arm Soft-IK".into()
                },
                is_char_left: is_left,
                shoulder_deformer_id: if is_left {
                    "deformer_arm_l_shoulder".into()
                } else {
                    "deformer_arm_r_shoulder".into()
                },
                elbow_deformer_id: if is_left {
                    "deformer_arm_l_elbow".into()
                } else {
                    "deformer_arm_r_elbow".into()
                },
                rest_shoulder: sh,
                rest_elbow: el,
                rest_wrist: wr,
                pole_sign: if is_left { 1.0 } else { -1.0 },
                soft_ratio: 0.92,
                target_x_param: tx_p.into(),
                target_y_param: ty_p.into(),
                weight_param: w_p.into(),
                shoulder_param: sh_p.into(),
                elbow_param: el_p.into(),
                workspace_radius: (l1 + l2) * 0.96,
            });
        }
    }
    chains
}

fn ik_chain_reach(chain: &IkChainDef) -> f32 {
    if chain.workspace_radius > 1.0 {
        chain.workspace_radius
    } else {
        let l1 = (chain.rest_elbow[0] - chain.rest_shoulder[0])
            .hypot(chain.rest_elbow[1] - chain.rest_shoulder[1])
            .max(10.0);
        let l2 = (chain.rest_wrist[0] - chain.rest_elbow[0])
            .hypot(chain.rest_wrist[1] - chain.rest_elbow[1])
            .max(10.0);
        (l1 + l2) * 0.96
    }
}

fn canvas_to_stage(
    p: Point2,
    doc: &SoulRigDocument,
    stage_rect: Rect,
    pan: Point2,
    zoom: f32,
) -> egui::Pos2 {
    let cw = doc.canvas.width.max(1) as f32;
    let ch = doc.canvas.height.max(1) as f32;
    let scale = (stage_rect.width() / cw).min(stage_rect.height() / ch) * zoom.clamp(0.25, 4.0);
    let center = stage_rect.center() + vec2(pan[0], pan[1]);
    pos2(
        center.x + (p[0] - cw * 0.5) * scale,
        center.y + (p[1] - ch * 0.5) * scale,
    )
}

fn stage_to_canvas(
    pos: egui::Pos2,
    doc: &SoulRigDocument,
    stage_rect: Rect,
    pan: Point2,
    zoom: f32,
) -> Point2 {
    let cw = doc.canvas.width.max(1) as f32;
    let ch = doc.canvas.height.max(1) as f32;
    let scale =
        ((stage_rect.width() / cw).min(stage_rect.height() / ch) * zoom.clamp(0.25, 4.0)).max(1e-4);
    let center = stage_rect.center() + vec2(pan[0], pan[1]);
    [
        (pos.x - center.x) / scale + cw * 0.5,
        (pos.y - center.y) / scale + ch * 0.5,
    ]
}

fn canvas_point_to_ik_normalized(chain: &IkChainDef, canvas_pos: Point2) -> (f32, f32) {
    let reach = ik_chain_reach(chain).max(1.0);
    let nx = ((canvas_pos[0] - chain.rest_shoulder[0]) / reach).clamp(-1.0, 1.0);
    let ny = ((chain.rest_shoulder[1] - canvas_pos[1]) / reach).clamp(-1.0, 1.0);
    (nx, ny)
}

fn rotate_2d(v: Point2, rad: f32) -> Point2 {
    let (s, c) = rad.sin_cos();
    [v[0] * c - v[1] * s, v[0] * s + v[1] * c]
}

fn compute_ik_handle_canvas_points(
    chain: &IkChainDef,
    params: &HashMap<String, f32>,
) -> (Point2, Point2, Point2) {
    let sh = chain.rest_shoulder;
    let w = params
        .get(&chain.weight_param)
        .copied()
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let fk_sh_deg = params.get(&chain.shoulder_param).copied().unwrap_or(0.0);
    let fk_el_deg = params.get(&chain.elbow_param).copied().unwrap_or(0.0);
    let (sh_deg, el_deg) = if w > 1e-3 {
        let nx = params
            .get(&chain.target_x_param)
            .copied()
            .unwrap_or(0.0)
            .clamp(-1.0, 1.0);
        let ny = params
            .get(&chain.target_y_param)
            .copied()
            .unwrap_or(0.0)
            .clamp(-1.0, 1.0);
        let (ik_sh, ik_el, _) = chain.solve_to_param_degrees(nx, ny);
        (
            fk_sh_deg + (ik_sh - fk_sh_deg) * w,
            fk_el_deg + (ik_el - fk_el_deg) * w,
        )
    } else {
        (fk_sh_deg, fk_el_deg)
    };
    let sign = if chain.is_char_left { -1.0_f32 } else { 1.0_f32 };
    let sh_rad = (sh_deg * sign).to_radians();
    let el_rad = ((sh_deg + el_deg) * sign).to_radians();
    let v1 = [
        chain.rest_elbow[0] - sh[0],
        chain.rest_elbow[1] - sh[1],
    ];
    let v2 = [
        chain.rest_wrist[0] - chain.rest_elbow[0],
        chain.rest_wrist[1] - chain.rest_elbow[1],
    ];
    let r1 = rotate_2d(v1, sh_rad);
    let r2 = rotate_2d(v2, el_rad);
    let elbow = [sh[0] + r1[0], sh[1] + r1[1]];
    let wrist = [elbow[0] + r2[0], elbow[1] + r2[1]];
    (sh, elbow, wrist)
}

#[allow(clippy::too_many_arguments)]
fn paint_soft_ik_handles(
    painter: &egui::Painter,
    doc: &SoulRigDocument,
    chains: &[IkChainDef],
    params: &HashMap<String, f32>,
    stage_rect: Rect,
    pan: Point2,
    zoom: f32,
    dragging: Option<IkArmSide>,
    hover_pos: Option<egui::Pos2>,
) {
    for chain in chains {
        let side = if chain.is_char_left {
            IkArmSide::Left
        } else {
            IkArmSide::Right
        };
        let (sh_c, el_c, wr_c) = compute_ik_handle_canvas_points(chain, params);
        let sh_p = canvas_to_stage(sh_c, doc, stage_rect, pan, zoom);
        let el_p = canvas_to_stage(el_c, doc, stage_rect, pan, zoom);
        let wr_p = canvas_to_stage(wr_c, doc, stage_rect, pan, zoom);

        let base_col = if chain.is_char_left {
            RIG_MINT
        } else {
            theme::LAVENDER
        };
        let is_drag = dragging == Some(side);
        let is_hover = hover_pos.is_some_and(|p| p.distance(wr_p) <= 26.0);
        let line_alpha = if is_drag { 195 } else { 115 };
        let bone_stroke = Stroke::new(
            if is_drag { 2.2_f32 } else { 1.5_f32 },
            Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), line_alpha),
        );
        painter.line_segment([sh_p, el_p], bone_stroke);
        painter.line_segment([el_p, wr_p], bone_stroke);
        painter.circle_filled(
            sh_p,
            3.5,
            Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 155),
        );
        painter.circle_filled(
            el_p,
            4.2,
            Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 185),
        );

        let outer_r = if is_drag {
            18.0
        } else if is_hover {
            16.5
        } else {
            14.5
        };
        let inner_r = if is_drag { 9.5 } else { 8.0 };
        painter.circle_filled(
            wr_p,
            outer_r,
            Color32::from_rgba_unmultiplied(
                base_col.r(),
                base_col.g(),
                base_col.b(),
                if is_drag { 62 } else if is_hover { 44 } else { 28 },
            ),
        );
        painter.circle_stroke(
            wr_p,
            outer_r,
            Stroke::new(
                if is_drag { 2.0_f32 } else { 1.4_f32 },
                Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 220),
            ),
        );
        painter.circle_stroke(
            wr_p,
            inner_r,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(245, 248, 255, 175),
            ),
        );
        let cross_st = Stroke::new(
            1.2_f32,
            Color32::from_rgba_unmultiplied(245, 248, 255, 200),
        );
        let g = 4.0;
        let tip = outer_r + 3.0;
        painter.line_segment([pos2(wr_p.x - tip, wr_p.y), pos2(wr_p.x - g, wr_p.y)], cross_st);
        painter.line_segment([pos2(wr_p.x + g, wr_p.y), pos2(wr_p.x + tip, wr_p.y)], cross_st);
        painter.line_segment([pos2(wr_p.x, wr_p.y - tip), pos2(wr_p.x, wr_p.y - g)], cross_st);
        painter.line_segment([pos2(wr_p.x, wr_p.y + g), pos2(wr_p.x, wr_p.y + tip)], cross_st);
        painter.text(
            pos2(wr_p.x, wr_p.y - outer_r - 5.0),
            Align2::CENTER_BOTTOM,
            if chain.is_char_left { "L" } else { "R" },
            FontId::proportional(10.0),
            base_col,
        );
    }
}

fn draw_ambient_swatch_chip(ui: &mut egui::Ui, label: &str, swatch: Color32, active: bool) -> bool {
    let font = FontId::proportional(theme::text::MICRO);
    let text_col = if active { theme::INK } else { theme::DIM };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, text_col);
    let chip_w = (galley.size().x + 24.0).ceil();
    let chip_h = 22.0_f32;
    let (rect, resp) = ui.allocate_exact_size(vec2(chip_w, chip_h), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if active {
            Color32::from_rgba_unmultiplied(54, 72, 118, 205)
        } else if resp.hovered() {
            Color32::from_rgba_unmultiplied(40, 50, 82, 170)
        } else {
            theme::GLASS_LO
        };
        let stroke = if active {
            Stroke::new(1.0_f32, swatch)
        } else {
            Stroke::new(1.0_f32, theme::EDGE)
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(8), fill);
        p.rect_stroke(rect, CornerRadius::same(8), stroke, StrokeKind::Inside);
        let dot_center = pos2(rect.left() + 9.0, rect.center().y);
        p.circle_filled(dot_center, 3.2, swatch);
        p.galley(
            pos2(rect.left() + 16.5, rect.center().y - galley.size().y * 0.5),
            galley,
            text_col,
        );
    }
    resp.clicked()
}

fn toggle_chip(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let fill = if active {
        Color32::from_rgba_unmultiplied(64, 118, 126, 185)
    } else {
        theme::GLASS_LO
    };
    let stroke = if active {
        Stroke::new(1.0_f32, RIG_MINT)
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };
    let btn = egui::Button::new(
        RichText::new(label)
            .size(theme::text::MICRO)
            .color(if active { theme::INK } else { theme::DIM }),
    )
    .fill(fill)
    .stroke(stroke)
    .corner_radius(CornerRadius::same(8));
    ui.add(btn).clicked()
}

fn draw_badge(ui: &mut egui::Ui, text: &str, tint: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 26))
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 95),
        ))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(tint));
        });
}

fn draw_tiny_tag(ui: &mut egui::Ui, text: &str, tint: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 30))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(9.5).color(tint));
        });
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_owned()
    } else {
        let head: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn truncate_id(id: &str, max_chars: usize) -> String {
    id.chars().take(max_chars).collect()
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

// ============================================================================
// 单元测试（纯离线可复现，零假绿）
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyCreds;
    impl CredentialProvider for DummyCreds {
        fn pairing_token(&self) -> Option<Zeroizing<String>> {
            Some(Zeroizing::new("studio_test_token_0000000000000000".to_owned()))
        }
    }

    struct EmptyCreds;
    impl CredentialProvider for EmptyCreds {
        fn pairing_token(&self) -> Option<Zeroizing<String>> {
            Some(Zeroizing::new("   ".to_owned()))
        }
    }

    #[test]
    fn semantic_parts_and_sides_roundtrip_cleanly() {
        for part in ALL_SEMANTIC_PARTS {
            assert!(!semantic_part_label(part).is_empty());
            assert!(!semantic_part_slug(part).is_empty());
        }
        assert_eq!(semantic_part_side_code(SemanticPart::EyeIrisLeft), "L");
        assert_eq!(semantic_part_side_code(SemanticPart::EyeIrisRight), "R");
        assert_eq!(semantic_part_side_code(SemanticPart::Face), "C");
        assert_eq!(
            semantic_part_with_side(SemanticPart::EyeIrisLeft, "R"),
            SemanticPart::EyeIrisRight
        );
        assert_eq!(
            semantic_part_with_side(SemanticPart::EyeIrisRight, "C"),
            SemanticPart::EyeIris
        );
    }

    #[test]
    fn simulated_speech_pcm_drives_behavior_lip_sync_envelope() {
        let pcm = synthesize_simulated_speech_pcm(SAMPLE_RATE, 3.6);
        assert_eq!(pcm.len(), (SAMPLE_RATE as f32 * 3.6).round() as usize);
        assert!(pcm.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));

        let (doc, _, _) = studio_rig::create_demo_rig("口型测试角色", None).unwrap();
        let mut behavior = BehaviorEngine::default();
        let mut params = doc.default_param_map();

        // 静音起首段（0..0.04s）应输出 0
        let silent_slice = &pcm[0..((SAMPLE_RATE as usize) * 30 / 1000)];
        let silent_level = behavior.drive_lip_sync_from_pcm_f32(silent_slice);
        assert_eq!(silent_level, 0.0);

        // 音节峰值段（约 1.06s 处）应明显张嘴
        let mid_start = (SAMPLE_RATE as usize) * 1040 / 1000;
        let mid_end = mid_start + (SAMPLE_RATE as usize) * 40 / 1000;
        let active_level = behavior.drive_lip_sync_from_pcm_f32(&pcm[mid_start..mid_end]);
        assert!(active_level > 0.35, "expected active lip level > 0.35, got {active_level}");

        for _ in 0..8 {
            behavior.update(&doc, &mut params, 1.0 / 60.0);
        }
        let mouth_y = params.get(PARAM_MOUTH_OPEN_Y).copied().unwrap_or(0.0);
        assert!(mouth_y > 0.25, "expected ParamMouthOpenY > 0.25, got {mouth_y}");
    }

    #[test]
    fn wav_pcm_decoder_produces_mono_samples_for_lip_sync() {
        // 构造一段 16-bit mono 48kHz WAV（10ms 正弦波）
        let frames = 480usize;
        let mut pcm_data = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / 48_000.0;
            let s = ((TAU * 440.0 * t).sin() * 20_000.0) as i16;
            pcm_data.extend_from_slice(&s.to_le_bytes());
        }
        let mut wav = Vec::new();
        let data_len = pcm_data.len() as u32;
        let riff_len = 36 + data_len;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&pcm_data);

        let (buf, mono) = decode_wav_to_buffer_and_mono(&wav).expect("WAV must decode");
        assert_eq!(buf.frame_count(), frames);
        assert_eq!(mono.len(), frames);
        let max_abs = mono.iter().fold(0.0_f32, |acc, &v| acc.max(v.abs()));
        assert!(max_abs > 0.5 && max_abs <= 1.0);
    }

    #[test]
    fn backend_dto_parsers_match_rig_routes_contract() {
        let projects = parse_projects_list(json!({
            "projects": [{
                "id": "rig-demo-01",
                "name": "砚青 · 灵动演示",
                "canvasWidth": 512,
                "canvasHeight": 640,
                "layerCount": 16,
                "meshCount": 16,
                "deformerCount": 14,
                "physicsCount": 4,
                "presetId": "yanqing-slow-hair-preset",
                "updatedAt": "2026-12-04T16:00:00Z"
            }]
        }))
        .expect("projects list");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "rig-demo-01");
        assert_eq!(projects[0].physics_count, 4);

        let (dir, plugins) = parse_plugins_list(json!({
            "pluginsDir": "/studio/rig-plugins",
            "plugins": [{
                "id": "inochi-json-exporter",
                "name": "开放模型 JSON 导出器",
                "version": "1.0.0",
                "kind": "exporter",
                "enabled": true,
                "description": "测试描述",
                "hasCommand": false
            }]
        }))
        .expect("plugins list");
        assert_eq!(dir, "/studio/rig-plugins");
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].kind, RigPluginKind::Exporter);

        let (report, reloaded_plugins) = parse_plugins_reload(json!({
            "report": {
                "added": ["p1"],
                "updated": [],
                "removed": [],
                "errors": [],
                "totalLoaded": 2
            },
            "plugins": []
        }))
        .expect("plugins reload");
        assert_eq!(report.added, vec!["p1"]);
        assert_eq!(report.total_loaded, 2);
        assert!(reloaded_plugins.is_empty());

        let gif = parse_export_gif(json!({
            "fileName": "demo-showcase.gif",
            "savedPath": "D:/exports/demo-showcase.gif",
            "byteLen": 102400,
            "width": 360,
            "height": 440,
            "frames": 24,
            "fps": 12,
            "motion": "showcase",
            "assetId": "asset-01"
        }))
        .expect("gif response");
        assert_eq!(gif.asset_id.as_deref(), Some("asset-01"));

        let exp = parse_export_plugin(json!({
            "outcome": {
                "pluginId": "inochi-json-exporter",
                "mode": "inochi_json",
                "fileName": "demo.json",
                "outputPath": "D:/exports/demo.json",
                "bytesWritten": 4096,
                "stdoutTail": ""
            }
        }))
        .expect("plugin export");
        assert_eq!(exp.bytes_written, 4096);
    }

    #[test]
    fn headless_state_evaluates_demo_rig_and_cpu_fallback_renders_nonempty_frame() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (doc, _, _) = studio_rig::create_demo_rig("无头回退测试", None).unwrap();
        state.install_document(doc);
        assert!(state.has_active_document());

        let doc_arc = state.active_doc.as_ref().unwrap().clone();
        let mut frame_params = state.base_params.clone();
        state.behavior.set_look_target(0.4, 0.2);
        state.behavior.update(&doc_arc, &mut frame_params, 1.0 / 60.0);
        state.physics.step(&doc_arc, &mut frame_params, 1.0 / 60.0);
        let evaluated = RigRuntime::evaluate_with_params(
            &doc_arc,
            &frame_params,
            state.physics.debug_chains(&doc_arc),
        );
        assert!(!evaluated.meshes.is_empty());

        let raster = state.cpu_rasterizer.as_ref().expect("CPU fallback rasterizer ready");
        let rgba = raster
            .render_rgba(&doc_arc, &evaluated, 160, 200, None)
            .expect("CPU fallback render succeeds");
        assert_eq!(rgba.len(), 160 * 200 * 4);
        let opaque_pixels = rgba.chunks_exact(4).filter(|px| px[3] > 20).count();
        assert!(opaque_pixels > 500, "rendered character must contain visible pixels");
    }

    #[test]
    fn headless_egui_renders_rig_studio_empty_and_active_three_columns() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 820.0))),
            ..Default::default()
        };

        // 1. 空态渲染无 panic
        let empty_out = ctx.run(raw_input.clone(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
            });
        });
        assert!(!empty_out.shapes.is_empty());

        // 2. 注入演示角色、模拟插件列表与模拟语流，完整渲染三栏工作台
        let (doc, _, _) = studio_rig::create_demo_rig("砚青 · 端到端 UI 验真", None).unwrap();
        state.projects.push(RigProjectSummaryDto {
            id: doc.id.clone(),
            name: doc.name.clone(),
            canvas_width: doc.canvas.width,
            canvas_height: doc.canvas.height,
            layer_count: doc.layers.len(),
            mesh_count: doc.meshes.len(),
            deformer_count: doc.deformers.len(),
            physics_count: doc.physics_groups.len(),
            preset_id: None,
            updated_at: doc.updated_at.clone(),
        });
        state.plugins.push(RigPluginItemDto {
            id: "inochi-json-exporter".to_owned(),
            name: "开放模型 JSON 导出器".to_owned(),
            version: "1.0.0".to_owned(),
            kind: RigPluginKind::Exporter,
            enabled: true,
            description: "测试导出插件".to_owned(),
            config: Value::Null,
            has_command: false,
        });
        state.install_document(doc);

        let active_out = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
            });
        });
        assert!(!active_out.shapes.is_empty());
        assert!(state.cpu_preview_tex.is_some());
    }

    #[test]
    fn lip_sync_releases_mouth_control_after_finish_and_stop() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        let (doc, _, _) = studio_rig::create_demo_rig("口型释放测试角色", None).unwrap();
        state.install_document(doc);

        let pcm = synthesize_simulated_speech_pcm(SAMPLE_RATE, 3.6);
        let mut sim_time = 0.0_f64;
        let mut step_once = |st: &mut RigStudioState| {
            sim_time += 1.0 / 60.0;
            let raw = egui::RawInput {
                time: Some(sim_time),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                let evaluated = st.step_and_evaluate(ctx, &audio);
                assert!(evaluated.is_some());
            });
        };

        // 1) 自然播放完毕：先在音节峰值处（~1.06s）驱动张嘴，随后令会话超时结束
        state.lip_sync = Some(LipSyncSession {
            mono_f32: pcm.clone(),
            sample_rate: SAMPLE_RATE,
            duration_ms: 3600,
            started_at: Instant::now() - Duration::from_millis(1060),
            use_audio_engine: false,
            label: "测试语流".to_owned(),
        });
        for _ in 0..8 {
            step_once(&mut state);
        }
        assert!(state.behavior.is_lip_sync_active());
        let driven_mouth = state.runtime.params.get(PARAM_MOUTH_OPEN_Y).copied().unwrap_or(0.0);
        assert!(driven_mouth > 0.2, "expected speech to open mouth, got {driven_mouth}");

        // 令会话自然结束
        if let Some(sess) = state.lip_sync.as_mut() {
            sess.started_at = Instant::now() - Duration::from_secs(10);
        }
        step_once(&mut state);
        assert!(state.lip_sync.is_none());
        assert!(!state.behavior.is_lip_sync_active());

        // 手动设置 ParamMouthOpenY = 0.8 -> 下一帧必须恢复响应 0.8 而非被锁死为 0.0
        state.base_params.insert(PARAM_MOUTH_OPEN_Y.to_owned(), 0.8);
        step_once(&mut state);
        let restored_mouth = state.runtime.params.get(PARAM_MOUTH_OPEN_Y).copied().unwrap_or(0.0);
        assert!(
            (restored_mouth - 0.8).abs() < 1e-4,
            "expected ParamMouthOpenY to restore to 0.8 after finish, got {restored_mouth}"
        );

        // 2) 点击「停止」按钮同样彻底释放控制权
        state.base_params.insert(PARAM_MOUTH_OPEN_Y.to_owned(), 0.0);
        state.lip_sync = Some(LipSyncSession {
            mono_f32: pcm,
            sample_rate: SAMPLE_RATE,
            duration_ms: 3600,
            started_at: Instant::now() - Duration::from_millis(1060),
            use_audio_engine: false,
            label: "测试语流".to_owned(),
        });
        for _ in 0..6 {
            step_once(&mut state);
        }
        assert!(state.behavior.is_lip_sync_active());

        state.stop_lip_sync_playback(&audio);
        assert!(state.lip_sync.is_none());
        assert!(!state.behavior.is_lip_sync_active());

        state.base_params.insert(PARAM_MOUTH_OPEN_Y.to_owned(), 0.8);
        step_once(&mut state);
        let after_stop = state.runtime.params.get(PARAM_MOUTH_OPEN_Y).copied().unwrap_or(0.0);
        assert!(
            (after_stop - 0.8).abs() < 1e-4,
            "expected ParamMouthOpenY to restore to 0.8 after stop, got {after_stop}"
        );
    }

    #[test]
    fn expr_lerp_clamps_narrow_parameter_range_and_converges() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        let (mut doc, _, _) = studio_rig::create_demo_rig("窄范围模型", None).unwrap();

        // 人为收窄 ParamAngleX 与 ParamMouthForm 边界，使 QuickExpression::Thinking 的原始目标越界
        for p in &mut doc.parameters {
            if p.id == PARAM_ANGLE_X {
                p.min = -5.0;
                p.max = 5.0;
            } else if p.id == PARAM_MOUTH_FORM {
                p.min = -0.2;
                p.max = 0.2;
            }
        }
        state.gaze_follow_enabled = false;
        state.install_document(doc);

        state.expr_targets.clear();
        for (pid, val) in QuickExpression::Thinking.target_params() {
            state.expr_targets.insert(pid.to_owned(), val);
        }
        state.expr_lerping = true;

        let mut sim_time = 0.0_f64;
        for _ in 0..120 {
            sim_time += 1.0 / 60.0;
            let raw = egui::RawInput {
                time: Some(sim_time),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                let _ = state.step_and_evaluate(ctx, &audio);
            });
            if !state.expr_lerping {
                break;
            }
        }

        assert!(
            !state.expr_lerping,
            "narrow-range model must finish expr_lerping without infinite 60fps spin"
        );
        assert!(!state.is_interacting());
        assert!((state.base_params[PARAM_ANGLE_X] - 5.0).abs() < 1e-4);
        assert!((state.base_params[PARAM_MOUTH_FORM] - (-0.2)).abs() < 1e-4);
    }

    #[test]
    fn pending_physics_edit_applies_in_place_without_cloning_document() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (doc, _, _) = studio_rig::create_demo_rig("物理零拷贝测试", None).unwrap();
        state.install_document(doc);

        let doc_arc = state.active_doc.as_ref().unwrap();
        assert_eq!(Arc::strong_count(doc_arc), 1);
        let ptr_before = Arc::as_ptr(doc_arc);

        state.pending_physics_edit = Some(PendingPhysicsEdit {
            group_id: None,
            wind: 1.25,
            gravity: 1.75,
            damping: 8.5,
            stiffness: 1.5,
        });
        assert!(state.is_interacting());

        state.apply_pending_physics_edit();
        assert!(state.pending_physics_edit.is_none());

        let doc_after = state.active_doc.as_ref().unwrap();
        assert_eq!(
            Arc::as_ptr(doc_after),
            ptr_before,
            "Arc::make_mut at frame start must mutate in place with zero deep clone"
        );
        assert!(!doc_after.physics_groups.is_empty());
        for g in &doc_after.physics_groups {
            assert!((g.wind[0] - 1.25).abs() < 1e-4);
            assert!((g.gravity[1] - 1.75).abs() < 1e-4);
            assert!((g.damping - 8.5).abs() < 1e-4);
        }
    }

    #[test]
    fn psd_upload_validation_and_atomic_export_roundtrip() {
        let dir = std::env::temp_dir().join(format!("soulrig_qa_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        // 1. 后台 PSD 校验：空文件 / 坏魔数 / 合法 8BPS
        let empty_psd = dir.join("empty.psd");
        std::fs::write(&empty_psd, b"").unwrap();
        assert!(read_and_validate_psd_for_upload(&empty_psd).is_err());

        let bad_magic = dir.join("fake.psd");
        std::fs::write(&bad_magic, b"PNG_NOT_PSD").unwrap();
        let bad_err = read_and_validate_psd_for_upload(&bad_magic).unwrap_err();
        assert!(bad_err.contains("8BPS"), "unexpected err: {bad_err}");

        let ok_psd = dir.join("valid.psd");
        std::fs::write(&ok_psd, b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00").unwrap();
        assert_eq!(read_and_validate_psd_for_upload(&ok_psd).unwrap().len(), 12);

        // 2. UI 侧 submit_psd_file 仅做轻量空路径与扩展名校验
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        state.submit_psd_file("http://127.0.0.1:47321", Path::new(""));
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_tone == BannerTone::Err);

        state.submit_psd_file("http://127.0.0.1:47321", Path::new("portrait.png"));
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_tone == BannerTone::Err);

        // 3. 原子导出写盘 + 覆盖 + 失败自动清理 .part
        let export_file = dir.join("yanqing.soulrig");
        let n1 = write_bytes_atomic(&export_file, b"SOULRIG_V1").expect("first atomic write");
        assert_eq!(n1, 10);
        assert_eq!(std::fs::read(&export_file).unwrap(), b"SOULRIG_V1");

        let n2 = write_bytes_atomic(&export_file, b"SOULRIG_V2_OK").expect("overwrite atomic write");
        assert_eq!(n2, 13);
        assert_eq!(std::fs::read(&export_file).unwrap(), b"SOULRIG_V2_OK");

        // 目标是已存在目录 -> 失败并清理 .part
        let bad_dest = dir.join("is_a_dir.psd");
        std::fs::create_dir(&bad_dest).unwrap();
        assert!(write_bytes_atomic(&bad_dest, b"8BPS").is_err());

        let lingering_parts: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(lingering_parts.is_empty(), "found leftover .part files: {lingering_parts:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_origin_and_bearer_token_security_baseline() {
        assert_eq!(
            validate_loopback_origin("http://127.0.0.1:47321").unwrap(),
            "http://127.0.0.1:47321"
        );
        assert_eq!(
            validate_loopback_origin("http://127.0.0.1:47321/").unwrap(),
            "http://127.0.0.1:47321"
        );
        assert_eq!(
            validate_loopback_origin("https://[::1]:47321").unwrap(),
            "https://[::1]:47321"
        );

        for rejected in [
            "http://127.0.0.1:47321/api",
            "http://127.0.0.1:47321/?x=1",
            "http://127.0.0.1:47321/#frag",
            "http://user@127.0.0.1:47321",
            "http://user:pass@127.0.0.1:47321",
            "http://localhost:47321",
            "http://192.168.1.2:47321",
            "ftp://127.0.0.1:47321",
        ] {
            assert!(
                validate_loopback_origin(rejected).is_err(),
                "origin must be rejected: {rejected}"
            );
        }

        let valid_creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let token: Zeroizing<String> = require_bearer_token(&valid_creds).expect("token present");
        assert_eq!(token.as_str(), "studio_test_token_0000000000000000");

        let empty_creds: Arc<dyn CredentialProvider> = Arc::new(EmptyCreds);
        assert!(require_bearer_token(&empty_creds).is_err());
    }

    #[test]
    fn low_fixes_zero_frame_wav_stale_reply_side_support_and_channel_reset() {
        // 1. 0 帧空 WAV 返回明确 Err
        let mut empty_wav = Vec::new();
        empty_wav.extend_from_slice(b"RIFF");
        empty_wav.extend_from_slice(&36u32.to_le_bytes());
        empty_wav.extend_from_slice(b"WAVE");
        empty_wav.extend_from_slice(b"fmt ");
        empty_wav.extend_from_slice(&16u32.to_le_bytes());
        empty_wav.extend_from_slice(&1u16.to_le_bytes());
        empty_wav.extend_from_slice(&1u16.to_le_bytes());
        empty_wav.extend_from_slice(&48_000u32.to_le_bytes());
        empty_wav.extend_from_slice(&96_000u32.to_le_bytes());
        empty_wav.extend_from_slice(&2u16.to_le_bytes());
        empty_wav.extend_from_slice(&16u16.to_le_bytes());
        empty_wav.extend_from_slice(b"data");
        empty_wav.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode_wav_to_buffer_and_mono(&empty_wav).is_err());

        // 2. 不可分左右侧语义识别
        assert!(!semantic_part_supports_sides(SemanticPart::Face));
        assert!(!semantic_part_supports_sides(SemanticPart::HairFront));
        assert!(!semantic_part_supports_sides(SemanticPart::MouthLip));
        assert!(!semantic_part_supports_sides(SemanticPart::Unknown));
        assert!(semantic_part_supports_sides(SemanticPart::EyeIris));
        assert!(semantic_part_supports_sides(SemanticPart::EyeIrisLeft));
        assert!(semantic_part_supports_sides(SemanticPart::EyeIrisRight));
        assert!(semantic_part_supports_sides(SemanticPart::HairSideLeft));

        // 3. BgReply::SoulrigLoaded 忽略过期工程响应
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (doc_a, _, _) = studio_rig::create_demo_rig("工程 A", None).unwrap();
        let (doc_b, _, _) = studio_rig::create_demo_rig("工程 B", None).unwrap();
        let id_a = doc_a.id.clone();
        let id_b = doc_b.id.clone();
        state.install_document(doc_b);
        assert_eq!(state.selected_project_id, id_b);

        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::SoulrigLoaded {
                project_id: id_a,
                result: Ok(doc_a),
            },
        );
        assert_eq!(state.selected_project_id, id_b);
        assert_eq!(state.active_doc.as_ref().unwrap().id, id_b);

        // 4. 通道断开时 send_bg 复位 busy 并报 Err
        let (dead_tx, dead_rx) = mpsc::channel::<BgRequest>();
        drop(dead_rx);
        state.bg_tx = dead_tx;
        state.in_flight_ops = 2;
        state.send_bg(BgRequest::ListProjects {
            origin: "http://127.0.0.1:47321".to_owned(),
        });
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_tone == BannerTone::Err);

        // 5. CPU 回退初始化失败时缓存错误标志不再每帧重解码
        let (mut broken_doc, _, _) = studio_rig::create_demo_rig("损坏纹理测试", None).unwrap();
        if let Some(tex) = broken_doc.textures.first_mut() {
            tex.png_bytes = b"not-a-valid-png".to_vec();
        }
        state.install_document(broken_doc);
        assert!(state.cpu_rasterizer.is_none());
        assert!(state.cpu_rasterizer_error.is_some());
    }

    #[test]
    fn min_window_1080x720_keeps_lip_sync_bar_visible() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (doc, _, _) = studio_rig::create_demo_rig("最小窗口布局测试", None).unwrap();
        state.install_document(doc);

        let ctx = egui::Context::default();
        // 模拟 1080x720 最小窗口扣减顶部标题与左侧导航后主工作区尺寸（~880x610）
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(880.0, 610.0));
        let raw_input = egui::RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        };
        let mut used_bottom = 0.0_f32;
        let out = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
                used_bottom = ui.min_rect().bottom();
            });
        });
        assert!(!out.shapes.is_empty());
        assert!(
            used_bottom <= viewport.bottom() + 2.0,
            "lip sync bar clipped in 1080x720 min window: used_bottom={used_bottom}, viewport_bottom={}",
            viewport.bottom()
        );
    }

    #[test]
    fn decompose_report_dto_deserialization_and_completed_reply_contract() {
        // 1. 完整 camelCase 服务端响应解析
        let payload = json!({
            "project": {
                "id": "rig-decomp-01",
                "name": "砚青单图立绘",
                "canvasWidth": 1024,
                "canvasHeight": 1024,
                "presetId": "yanqing-slow-hair-preset",
                "updatedAt": "2026-12-04T18:30:00Z",
                "layers": [],
                "stats": {
                    "layerCount": 18,
                    "meshCount": 18,
                    "deformerCount": 14,
                    "physicsCount": 4,
                    "vertexCount": 2400,
                    "triangleCount": 4200
                }
            },
            "decomposeReport": {
                "mode": "hybrid_cloud",
                "width": 1024,
                "height": 1024,
                "hadTransparentBg": false,
                "layerCount": 18,
                "cloudProfileUsed": "nano-banana-pro",
                "cloudModelUsed": "gemini-3-pro-image",
                "cloudHits": 3,
                "cloudFallbacks": 1,
                "auxReports": [
                    {
                        "slot": "face_clean",
                        "source": "cloud_aligned",
                        "dx": 0.75,
                        "dy": -0.5,
                        "scale": 1.002,
                        "nccScore": 0.91,
                        "note": "aligned cleanly"
                    },
                    {
                        "slot": "hair_back_clean",
                        "source": "cloud_rejected_fallback",
                        "dx": 4.5,
                        "dy": -3.2,
                        "scale": 0.97,
                        "nccScore": 0.18,
                        "note": "NCC 低于阈值，已自动回退本地修复"
                    }
                ],
                "warnings": [
                    "后发云端补全相关度偏低，已安全回退本地补全以防重影"
                ]
            }
        });
        let (project, report) = parse_decompose_result(payload).expect("parse decompose response");
        assert_eq!(project.id, "rig-decomp-01");
        assert_eq!(report.mode, "hybrid_cloud");
        assert_eq!(report.width, 1024);
        assert_eq!(report.height, 1024);
        assert!(!report.had_transparent_bg);
        assert_eq!(report.layer_count, 18);
        assert_eq!(report.cloud_profile_used.as_deref(), Some("nano-banana-pro"));
        assert_eq!(report.cloud_model_used.as_deref(), Some("gemini-3-pro-image"));
        assert_eq!(report.cloud_hits, 3);
        assert_eq!(report.cloud_fallbacks, 1);
        assert_eq!(report.aux_reports.len(), 2);
        assert!((report.aux_reports[0].ncc_score - 0.91).abs() < 1e-4);
        assert_eq!(report.warnings.len(), 1);

        // 2. 极简缺省 JSON 验证 #[serde(default)] 全字段容错
        let minimal: DecomposeReportDto = serde_json::from_value(json!({})).expect("default dto");
        assert!(minimal.mode.is_empty());
        assert_eq!(minimal.layer_count, 0);
        assert!(minimal.cloud_profile_used.is_none());
        assert!(minimal.aux_reports.is_empty());
        assert!(minimal.warnings.is_empty());

        // 3. 缺少 project 字段返回明确 Err
        assert!(parse_decompose_result(json!({ "decomposeReport": {} })).is_err());

        // 4. BgReply::DecomposeCompleted 自动写入工程列表、选中工程、保存报告并触发加载 .soulrig
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (tx, rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::DecomposeCompleted {
                project: project.clone(),
                report: report.clone(),
            },
        );
        assert_eq!(state.selected_project_id, "rig-decomp-01");
        assert_eq!(state.projects.len(), 1);
        assert_eq!(state.projects[0].id, "rig-decomp-01");
        assert_eq!(state.projects[0].layer_count, 18);
        assert!(state.last_decompose_report.is_some());
        assert!(state.decompose_report_expanded);
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(state.banner_text.contains("18 层"));

        let queued: Vec<BgRequest> = rx.try_iter().collect();
        assert_eq!(queued.len(), 2);
        assert!(matches!(queued[0], BgRequest::ListProjects { .. }));
        assert!(matches!(
            queued[1],
            BgRequest::LoadSoulrig { ref project_id, .. } if project_id == "rig-decomp-01"
        ));

        // 再次收到同一工程 ID 时覆盖而非重复插入
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::DecomposeCompleted { project, report },
        );
        assert_eq!(state.projects.len(), 1);

        // 失败回复更新为 Err 横幅
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::DecomposeFailed("测试错误".to_owned()),
        );
        assert!(state.banner_tone == BannerTone::Err);
        assert!(state.banner_text.contains("测试错误"));
    }

    #[test]
    fn decompose_image_validation_magic_bytes_and_drop_routing() {
        let dir = std::env::temp_dir().join(format!("soulrig_decomp_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        // 1. 合法 PNG / JPEG / WebP 魔数校验通过
        let png_path = dir.join("portrait.png");
        std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        assert_eq!(read_and_validate_image_for_decompose(&png_path).unwrap().len(), 16);

        let jpg_path = dir.join("portrait.jpg");
        std::fs::write(&jpg_path, [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).unwrap();
        assert_eq!(read_and_validate_image_for_decompose(&jpg_path).unwrap().len(), 6);

        let webp_path = dir.join("portrait.webp");
        std::fs::write(&webp_path, b"RIFF\x24\x00\x00\x00WEBPVP8 ").unwrap();
        assert_eq!(read_and_validate_image_for_decompose(&webp_path).unwrap().len(), 16);

        // 2. 空文件 / 目录 / 畸形魔数拦截
        let empty_path = dir.join("empty.png");
        std::fs::write(&empty_path, b"").unwrap();
        assert!(read_and_validate_image_for_decompose(&empty_path).is_err());

        let subdir = dir.join("folder.png");
        std::fs::create_dir(&subdir).unwrap();
        assert!(read_and_validate_image_for_decompose(&subdir).is_err());

        let fake_txt = dir.join("fake.png");
        std::fs::write(&fake_txt, b"NOT_AN_IMAGE_PAYLOAD").unwrap();
        assert!(read_and_validate_image_for_decompose(&fake_txt).is_err());

        let psd_disguised = dir.join("psd_as_jpg.jpg");
        std::fs::write(&psd_disguised, b"8BPS\x00\x01\x00\x00").unwrap();
        assert!(read_and_validate_image_for_decompose(&psd_disguised).is_err());

        let wav_riff = dir.join("wav_as_webp.webp");
        std::fs::write(&wav_riff, b"RIFF\x24\x00\x00\x00WAVEfmt ").unwrap();
        assert!(read_and_validate_image_for_decompose(&wav_riff).is_err());

        let truncated_webp = dir.join("short.webp");
        std::fs::write(&truncated_webp, b"RIFF\x00\x00\x00\x00WEB").unwrap();
        assert!(read_and_validate_image_for_decompose(&truncated_webp).is_err());

        // 3. UI 侧轻量校验（严禁同步读盘）与独立拆层短命线程路由（零队头阻塞）
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        state.submit_decompose_image(None, "http://127.0.0.1:47321", Path::new(""));
        assert!(!state.decompose_in_flight);
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_tone == BannerTone::Err);

        state.submit_decompose_image(None, "http://127.0.0.1:47321", Path::new("sheet.bmp"));
        assert!(!state.decompose_in_flight);
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_tone == BannerTone::Err);

        // 即使路径不存在，UI 线程也不做同步 fs::read，而是把校验交给独立 studio-rig-decompose 线程；
        // 且绝不塞入单串行 studio-rig-worker (bg_tx) 队列！
        let ctx = egui::Context::default();
        let nonexistent_webp = dir.join("not_yet_on_disk.WEBP");
        state.decompose_mode = DecomposeModeChoice::LocalFast;
        state.submit_decompose_image(Some(&ctx), "http://127.0.0.1:47321", &nonexistent_webp);
        assert!(state.decompose_in_flight);
        assert!(state.is_busy());
        assert_eq!(state.in_flight_ops, 0);
        assert!(state.banner_text.contains("纯本地极速拆层"));
        assert!(
            rx.try_recv().is_err(),
            "decompose must run on dedicated thread and never block studio-rig-worker queue"
        );

        // 等待独立拆层线程读盘校验失败并经 poll 复位 decompose_in_flight
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.decompose_in_flight && Instant::now() < deadline {
            state.poll("http://127.0.0.1:47321", &audio);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !state.decompose_in_flight,
            "decompose_in_flight must reset to false after DecomposeFailed"
        );
        assert!(state.banner_tone == BannerTone::Err);
        assert_eq!(state.in_flight_ops, 0);

        // 4. 拖入 .png 走独立拆层线程（端到端本地回环 Mock 验证 POST /api/v1/rigs/decompose-image）
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
        let mock_addr = listener.local_addr().expect("mock addr");
        let mock_origin = format!("http://{mock_addr}");
        let server_handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept decompose request");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut req_buf = vec![0u8; 8192];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req_text = String::from_utf8_lossy(&req_buf[..n]).into_owned();
            let body = serde_json::to_string(&json!({
                "ok": true,
                "data": {
                    "project": {
                        "id": "rig-mock-01",
                        "name": "portrait",
                        "canvasWidth": 512,
                        "canvasHeight": 512,
                        "updatedAt": "2026-12-04T19:00:00Z",
                        "layers": [],
                        "stats": { "layerCount": 16, "meshCount": 16, "deformerCount": 12, "physicsCount": 3 }
                    },
                    "decomposeReport": {
                        "mode": "hybrid_cloud",
                        "width": 512,
                        "height": 512,
                        "hadTransparentBg": true,
                        "layerCount": 16,
                        "cloudHits": 2,
                        "cloudFallbacks": 0,
                        "auxReports": [],
                        "warnings": []
                    }
                }
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            req_text
        });

        state.workstation = RigWorkstation::PsdDraftAccelerator;
        state.decompose_mode = DecomposeModeChoice::HybridCloud;
        let _ = ctx.run(
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(png_path.clone()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ctx| {
                state.handle_file_drop(ctx, &mock_origin);
            },
        );
        // A1：云端模式在未确认前必须先进入确认弹窗拦截，绝不静默发请求
        assert!(
            state.pending_cloud_action.is_some(),
            "HybridCloud drop must trigger cloud consent dialog before uploading"
        );
        assert!(!state.decompose_in_flight);
        assert!(state.confirm_pending_cloud_action(Some(&ctx)));
        assert!(state.pending_cloud_action.is_none());
        assert!(state.decompose_in_flight);
        assert!(state.banner_text.contains("正在端云拆层与自动绑定"));
        assert!(rx.try_recv().is_err());

        let deadline = Instant::now() + Duration::from_secs(5);
        while state.decompose_in_flight && Instant::now() < deadline {
            state.poll(&mock_origin, &audio);
            std::thread::sleep(Duration::from_millis(10));
        }
        let req_text = server_handle.join().expect("mock server thread join");
        assert!(req_text.starts_with("POST /api/v1/rigs/decompose-image "));
        assert!(req_text.contains("\"mode\":\"hybrid_cloud\""));
        assert!(!state.decompose_in_flight);
        assert_eq!(state.selected_project_id, "rig-mock-01");
        // DecomposeCompleted 后续仅往串行 worker 派发 ListProjects + LoadSoulrig
        let queued: Vec<BgRequest> = rx.try_iter().collect();
        assert_eq!(queued.len(), 2);
        assert!(matches!(queued[0], BgRequest::ListProjects { .. }));
        assert!(matches!(queued[1], BgRequest::LoadSoulrig { .. }));
        assert_eq!(state.in_flight_ops, 2);

        // 5. 拆层完成后拖入 .psd 走导入 PSD，拖入不支持格式报 Warn
        let _ = ctx.run(
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(dir.join("yanqing.psd")),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ctx| {
                state.handle_file_drop(ctx, "http://127.0.0.1:47321");
            },
        );
        assert!(matches!(
            rx.try_recv().expect("dropped psd triggers import"),
            BgRequest::ImportPsd { .. }
        ));

        let _ = ctx.run(
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(dir.join("notes.txt")),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ctx| {
                state.handle_file_drop(ctx, "http://127.0.0.1:47321");
            },
        );
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompose_in_flight_blocks_drop_reentry_and_psd_submit() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;
        let ctx = egui::Context::default();

        // 模拟单图拆层正在独立线程运行，同时串行 worker 有 1 个常规请求在途
        state.decompose_in_flight = true;
        state.in_flight_ops = 1;
        assert!(state.is_busy());

        // 1. 拆层进行中拖入图片：必须拦截并给出 Warn 提示，不发任何请求
        let _ = ctx.run(
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(PathBuf::from("portrait_second.png")),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ctx| {
                state.handle_file_drop(ctx, "http://127.0.0.1:47321");
            },
        );
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(
            state.banner_text.contains("当前正在拆层，请等待本次完成后再拖入新文件"),
            "unexpected warn text: {}",
            state.banner_text
        );
        assert!(state.decompose_in_flight);
        assert_eq!(state.in_flight_ops, 1);
        assert!(rx.try_recv().is_err());

        // 2. 拆层进行中拖入 PSD：同样拦截并报 Warn，不入队 ImportPsd
        state.set_banner(BannerTone::Info, "reset");
        let _ = ctx.run(
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(PathBuf::from("layered_character.psd")),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ctx| {
                state.handle_file_drop(ctx, "http://127.0.0.1:47321");
            },
        );
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(state.banner_text.contains("当前正在拆层，请等待本次完成后再拖入新文件"));
        assert!(rx.try_recv().is_err());

        // 3. 直接调用 submit_psd_file / submit_decompose_image 也受重入互斥保护
        state.submit_psd_file("http://127.0.0.1:47321", Path::new("direct.psd"));
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(rx.try_recv().is_err());

        state.submit_decompose_image(Some(&ctx), "http://127.0.0.1:47321", Path::new("direct.webp"));
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(rx.try_recv().is_err());

        // 4. 经 poll 收到 DecomposeFailed 复位 decompose_in_flight，且不影响串行 worker 的 in_flight_ops
        state
            .reply_tx
            .send(BgReply::DecomposeFailed("模拟超时".to_owned()))
            .unwrap();
        state.poll("http://127.0.0.1:47321", &audio);
        assert!(!state.decompose_in_flight);
        assert_eq!(state.in_flight_ops, 1);
        assert!(state.banner_tone == BannerTone::Err);
    }

    #[test]
    fn soulrig_loaded_preserves_decompose_warning_banner_once() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (tx, _rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        let (doc_warn, _, _) = studio_rig::create_demo_rig("拆层降级角色", None).unwrap();
        let warn_pid = doc_warn.id.clone();
        let (doc_other, _, _) = studio_rig::create_demo_rig("过期工程", None).unwrap();
        let other_pid = doc_other.id.clone();

        let project_dto = RigProjectDetailDto {
            id: warn_pid.clone(),
            name: doc_warn.name.clone(),
            canvas_width: doc_warn.canvas.width,
            canvas_height: doc_warn.canvas.height,
            preset_id: None,
            updated_at: doc_warn.updated_at.clone(),
            layers: Vec::new(),
            stats: RigProjectStatsDto {
                layer_count: doc_warn.layers.len(),
                mesh_count: doc_warn.meshes.len(),
                deformer_count: doc_warn.deformers.len(),
                physics_count: doc_warn.physics_groups.len(),
                vertex_count: 0,
                triangle_count: 0,
            },
        };
        let warn_report = DecomposeReportDto {
            mode: "hybrid_cloud".to_owned(),
            width: 1024,
            height: 1024,
            had_transparent_bg: false,
            layer_count: 16,
            cloud_hits: 2,
            cloud_fallbacks: 2,
            warnings: vec![
                "后发云端配准相关度偏低，已回退本地补全".to_owned(),
                "未检测到透明背景，已启用边缘软抠图".to_owned(),
            ],
            ..Default::default()
        };

        // 1. DecomposeCompleted 携带 2 条 warnings -> 记录 recent_decompose_warn_project
        state.decompose_in_flight = true;
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::DecomposeCompleted {
                project: project_dto.clone(),
                report: warn_report,
            },
        );
        assert!(!state.decompose_in_flight);
        assert_eq!(
            state.recent_decompose_warn_project,
            Some((warn_pid.clone(), 2))
        );
        assert!(state.banner_tone == BannerTone::Warn);

        // 2. 过期工程的 SoulrigLoaded 不应误消耗告警记录
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::SoulrigLoaded {
                project_id: other_pid,
                result: Ok(doc_other),
            },
        );
        assert_eq!(
            state.recent_decompose_warn_project,
            Some((warn_pid.clone(), 2))
        );

        // 3. 紧随其后的同工程 SoulrigLoaded 必须消耗记录并保留 BannerTone::Warn 与降级提示
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::SoulrigLoaded {
                project_id: warn_pid.clone(),
                result: Ok(doc_warn.clone()),
            },
        );
        assert!(state.recent_decompose_warn_project.is_none());
        assert!(state.banner_tone == BannerTone::Warn);
        assert!(
            state.banner_text.contains("（含 2 条拆层降级提示，见左侧拆层报告）"),
            "unexpected loaded banner: {}",
            state.banner_text
        );

        // 4. 之后再重新加载该工程，记录已消耗，应恢复 BannerTone::Ok
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::SoulrigLoaded {
                project_id: warn_pid.clone(),
                result: Ok(doc_warn.clone()),
            },
        );
        assert!(state.banner_tone == BannerTone::Ok);

        // 5. 无 warnings 的拆层完成，随后加载直接为 BannerTone::Ok
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::DecomposeCompleted {
                project: project_dto,
                report: DecomposeReportDto {
                    mode: "local_fast".to_owned(),
                    width: 512,
                    height: 512,
                    layer_count: 16,
                    ..Default::default()
                },
            },
        );
        assert!(state.recent_decompose_warn_project.is_none());
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::SoulrigLoaded {
                project_id: warn_pid,
                result: Ok(doc_warn),
            },
        );
        assert!(state.banner_tone == BannerTone::Ok);
    }

    #[test]
    fn min_window_1080x720_lip_sync_stop_button_and_long_status_no_horizontal_overflow() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (doc, _, _) = studio_rig::create_demo_rig("窄屏口型与长状态条测试", None).unwrap();
        state.install_document(doc);

        // 开启播放态使「停止」按钮可见，并注入超长状态条文案与拆层中状态
        let pcm = synthesize_simulated_speech_pcm(SAMPLE_RATE, 2.0);
        state.lip_sync = Some(LipSyncSession {
            mono_f32: pcm,
            sample_rate: SAMPLE_RATE,
            duration_ms: 2000,
            started_at: Instant::now(),
            use_audio_engine: false,
            label: "砚青原声 · 超长测试标签验证窄屏截断".to_owned(),
        });
        state.decompose_in_flight = true;
        state.set_banner(
            BannerTone::Warn,
            "已载入「示例单图立绘极长测试名称」（19 网格 · 14 Deformer · 4 物理组）（含 3 条拆层降级提示，见左侧拆层报告）——附加超长路径 /workspace/studio/exports/very_long_directory_name_to_verify_status_strip_truncation_without_overflow_in_1080x720_window.soulrig",
        );

        let ctx = egui::Context::default();
        // 0. 单独验真 draw_status_strip 与 draw_toolbar 在 880px 下的水平边界
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(880.0, 610.0));
        let mut status_right = 0.0_f32;
        let mut toolbar_right = 0.0_f32;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    state.draw_toolbar(ui, "http://127.0.0.1:47321", &[]);
                    toolbar_right = ui.min_rect().right();
                    state.draw_status_strip(ui);
                    status_right = ui.min_rect().right();
                });
            },
        );
        assert!(
            toolbar_right <= viewport.right() + 2.0,
            "toolbar overflow: toolbar_right={toolbar_right}, viewport_right={}",
            viewport.right()
        );
        assert!(
            status_right <= viewport.right() + 2.0,
            "status strip overflow with long banner: status_right={status_right}, viewport_right={}",
            viewport.right()
        );

        // 1. 1080x720 最小窗口主工作区（~880x610）：整页水平与垂直均不得溢出
        let mut used_right = 0.0_f32;
        let mut used_bottom = 0.0_f32;
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
                    used_right = ui.min_rect().right();
                    used_bottom = ui.min_rect().bottom();
                });
            },
        );
        assert!(!out.shapes.is_empty());
        assert!(
            used_right <= viewport.right() + 2.0,
            "horizontal overflow in 1080x720 min window with stop button & long banner: used_right={used_right}, toolbar_right={toolbar_right}, status_right={status_right}, viewport_right={}",
            viewport.right()
        );
        assert!(
            used_bottom <= viewport.bottom() + 2.0,
            "vertical overflow in 1080x720 min window: used_bottom={used_bottom}, viewport_bottom={}",
            viewport.bottom()
        );

        // 2. 直接压测极限最窄中栏 center_w = 320.0 下播放口型（显示「停止」按钮）无水平溢出
        for tts_busy in [false, true] {
            state.tts_busy = tts_busy;
            let bar_viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 140.0));
            let mut bar_right = 0.0_f32;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(bar_viewport),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            state.draw_lip_sync_bar(ui, &audio, 320.0);
                            bar_right = ui.min_rect().right();
                        });
                },
            );
            assert!(
                bar_right <= 320.0 + 1.0,
                "lip sync bar with Stop button overflowed at center_w=320 (tts_busy={tts_busy}): bar_right={bar_right}"
            );
        }
    }

    #[test]
    fn min_window_1080x720_with_decompose_controls_and_report_card_has_no_overflow() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        // 模拟 1080x720 最小窗口主工作区（~880x610）
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(880.0, 610.0));
        let raw_input = egui::RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        };

        // 1. 空态（含单图一键拆层工具栏 + 引导双按钮）无溢出
        let mut empty_bottom = 0.0_f32;
        let empty_out = ctx.run(raw_input.clone(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
                empty_bottom = ui.min_rect().bottom();
            });
        });
        assert!(!empty_out.shapes.is_empty());
        assert!(
            empty_bottom <= viewport.bottom() + 2.0,
            "empty state clipped in 1080x720 min window: empty_bottom={empty_bottom}, viewport_bottom={}",
            viewport.bottom()
        );

        // 2. 注入演示角色 + 完整 4 路拆层配准报告 + 多条 warnings（展开态与收起态分别验真）
        let (doc, _, _) = studio_rig::create_demo_rig("单图拆层最小窗口测试", None).unwrap();
        state.install_document(doc);
        state.last_decompose_report = Some(DecomposeReportDto {
            mode: "hybrid_cloud".to_owned(),
            width: 1024,
            height: 1024,
            had_transparent_bg: false,
            layer_count: 19,
            cloud_profile_used: Some("default-cloud-profile".to_owned()),
            cloud_model_used: Some("gemini-3-pro-image".to_owned()),
            cloud_hits: 3,
            cloud_fallbacks: 1,
            aux_reports: vec![
                DecomposeAuxReportDto {
                    slot: "face_clean".to_owned(),
                    source: "cloud_aligned".to_owned(),
                    dx: 0.5,
                    dy: -0.25,
                    scale: 1.001,
                    ncc_score: 0.93,
                    note: "亚像素配准通过".to_owned(),
                },
                DecomposeAuxReportDto {
                    slot: "eyes_sclera_clean".to_owned(),
                    source: "cloud_aligned".to_owned(),
                    dx: -0.25,
                    dy: 0.5,
                    scale: 0.999,
                    ncc_score: 0.89,
                    note: String::new(),
                },
                DecomposeAuxReportDto {
                    slot: "mouth_open_ref".to_owned(),
                    source: "local_fallback".to_owned(),
                    dx: 0.0,
                    dy: 0.0,
                    scale: 1.0,
                    ncc_score: 1.0,
                    note: "本地快速口腔补全".to_owned(),
                },
                DecomposeAuxReportDto {
                    slot: "hair_back_clean".to_owned(),
                    source: "cloud_rejected_fallback".to_owned(),
                    dx: 3.5,
                    dy: -2.0,
                    scale: 0.975,
                    ncc_score: 0.19,
                    note: "相关度低于阈值，已安全回退本地补全防重影".to_owned(),
                },
            ],
            warnings: vec![
                "未检测到透明背景，已启用边缘泛洪软抠图".to_owned(),
                "后发云端补全 NCC 偏低，已回退本地补全".to_owned(),
                "建议在左栏微调发饰语义与物理摆锤刚度".to_owned(),
            ],
        });

        for (mode, expanded) in [
            (DecomposeModeChoice::TurnaroundV5, true),
            (DecomposeModeChoice::IndustrialV4, true),
            (DecomposeModeChoice::IndustrialV3, true),
            (DecomposeModeChoice::HybridCloud, true),
            (DecomposeModeChoice::LocalFast, false),
        ] {
            state.decompose_mode = mode;
            state.decompose_mode_user_locked = true;
            state.decompose_report_expanded = expanded;
            state.soft_ik_enabled = mode == DecomposeModeChoice::IndustrialV4;
            let mut used_bottom = 0.0_f32;
            let out = ctx.run(raw_input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
                    used_bottom = ui.min_rect().bottom();
                });
            });
            assert!(!out.shapes.is_empty());
            assert!(
                used_bottom <= viewport.bottom() + 2.0,
                "decompose UI overflow in 1080x720 min window (mode={mode:?}, expanded={expanded}): used_bottom={used_bottom}, viewport_bottom={}",
                viewport.bottom()
            );
        }
    }

    #[test]
    fn industrial_v3_hot_swap_controls_and_payload_contract() {
        let dir = std::env::temp_dir().join(format!(
            "soulrig_v3_ui_payload_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let png_path = dir.join("char.png");
        std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();

        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, _rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        // 1. 收到启用的 seethrough-industrial-v3 插件后仅记录提示，绝不静默切离纯本地 LocalFast；
        //    用户主动切换到 IndustrialV3 时才自动绑定插件 ID 与默认分辨率 1536。
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::PluginsLoaded(Ok((
                "D:/studio/rig-plugins".to_owned(),
                vec![RigPluginItemDto {
                    id: "seethrough-industrial-v3".to_owned(),
                    name: "See-through 31层工业拆件引擎 v3".to_owned(),
                    version: "3.0.0".to_owned(),
                    kind: RigPluginKind::Decomposer,
                    enabled: true,
                    description: "31层".to_owned(),
                    config: json!({
                        "industrial_engine": "seethrough_cloud_v3",
                        "default_max_dim": 1536
                    }),
                    has_command: false,
                }],
            ))),
        );
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);
        assert!(state.available_industrial_plugin_hint.is_some());
        state.select_decompose_mode(DecomposeModeChoice::IndustrialV3);
        assert_eq!(state.decompose_mode, DecomposeModeChoice::IndustrialV3);
        assert_eq!(state.selected_decomposer_plugin_id, "seethrough-industrial-v3");
        assert_eq!(state.resolve_decompose_target_max_dim(), 1536);

        // 2. 配置热插拔云端渠道 + 模型，验证 POST /api/v1/rigs/decompose-image 完整下发字段
        state.selected_profile_id = "profile-cloud-a".to_owned();
        state.decompose_model = "gpt-image-2.6-sunburst".to_owned();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let mock_origin = format!("http://{mock_addr}");
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = vec![0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = serde_json::to_string(&json!({
                "ok": true,
                "data": {
                    "project": {
                        "id": "rig-v3-ui-01",
                        "name": "char",
                        "canvasWidth": 1536,
                        "canvasHeight": 2048,
                        "updatedAt": "2026-12-06T03:00:00Z",
                        "layers": [],
                        "stats": { "layerCount": 31, "meshCount": 31, "deformerCount": 20, "physicsCount": 4 }
                    },
                    "decomposeReport": {
                        "mode": "industrial_v3",
                        "width": 1536,
                        "height": 2048,
                        "hadTransparentBg": false,
                        "layerCount": 31,
                        "cloudProfileUsed": "profile-cloud-a",
                        "cloudModelUsed": "gpt-image-2.6-sunburst",
                        "cloudHits": 5,
                        "cloudFallbacks": 0,
                        "auxReports": [],
                        "warnings": []
                    }
                }
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            req_text
        });

        let ctx = egui::Context::default();
        state.submit_decompose_image(Some(&ctx), &mock_origin, &png_path);
        assert!(
            state.pending_cloud_action.is_some(),
            "IndustrialV3 submit must await cloud consent confirmation"
        );
        assert!(!state.decompose_in_flight);
        assert!(state.confirm_pending_cloud_action(Some(&ctx)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.decompose_in_flight && Instant::now() < deadline {
            state.poll(&mock_origin, &audio);
            std::thread::sleep(Duration::from_millis(10));
        }
        let req_text = srv.join().unwrap();
        assert!(req_text.contains("\"mode\":\"industrial_v3\""), "{req_text}");
        assert!(req_text.contains("\"profileId\":\"profile-cloud-a\""), "{req_text}");
        assert!(req_text.contains("\"model\":\"gpt-image-2.6-sunburst\""), "{req_text}");
        assert!(
            req_text.contains("\"decomposerPluginId\":\"seethrough-industrial-v3\""),
            "{req_text}"
        );
        assert!(req_text.contains("\"targetMaxDim\":1536"), "{req_text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn industrial_v3_profile_filtering_and_ui_state_resets_behave_cleanly() {
        use crate::api::ModelCapabilities;

        // 1. modelscopeAsync（驼峰）与 modelscope_async 均应被过滤；空 models 表应与服务端一致返回 false
        let mut async_only_profile = Profile {
            id: "ms-async".to_owned(),
            label: "ModelScope Async".to_owned(),
            provider: "modelscope".to_owned(),
            model: "qwen-image-edit".to_owned(),
            credential_configured: Some(true),
            ..Default::default()
        };
        async_only_profile.models.insert(
            "qwen-image-edit".to_owned(),
            ModelCapabilities {
                edit_support: true,
                edit_format: Some("modelscopeAsync".to_owned()),
                ..Default::default()
            },
        );
        assert!(
            !profile_supports_cloud_edit(&async_only_profile),
            "camelCase modelscopeAsync must be filtered out"
        );
        assert!(profile_available_edit_models(&async_only_profile).is_empty());

        let empty_models_profile = Profile {
            id: "empty-models".to_owned(),
            label: "No Models".to_owned(),
            provider: "openai-compat".to_owned(),
            model: "some-model".to_owned(),
            credential_configured: Some(true),
            ..Default::default()
        };
        assert!(
            !profile_supports_cloud_edit(&empty_models_profile),
            "empty profile.models must return false to align with server resolve_profile_edit_model"
        );

        let mut sync_profile = Profile {
            id: "sync-cloud".to_owned(),
            label: "Sync Cloud".to_owned(),
            provider: "openai-compat".to_owned(),
            model: "gpt-image-2.6-sunburst".to_owned(),
            credential_configured: Some(true),
            ..Default::default()
        };
        sync_profile.models.insert(
            "gpt-image-2.6-sunburst".to_owned(),
            ModelCapabilities {
                edit_support: true,
                edit_format: Some("openaiMultipart".to_owned()),
                ..Default::default()
            },
        );
        sync_profile.models.insert(
            "async-edit".to_owned(),
            ModelCapabilities {
                edit_support: true,
                edit_format: Some("modelscopeAsync".to_owned()),
                ..Default::default()
            },
        );
        assert!(profile_supports_cloud_edit(&sync_profile));
        assert_eq!(
            profile_available_edit_models(&sync_profile),
            vec!["gpt-image-2.6-sunburst".to_owned()]
        );

        // 2. 状态复位：禁用选中插件 -> 清空 selected_decomposer_plugin_id；切回 HybridCloud/LocalFast -> 清空 v3 插件并回到 1024；
        //    切回"自动首选" -> 清空 decompose_model；显式禁用 v3 插件后 draw() 不应强制切回 IndustrialV3
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, _rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        let v3_plugin = RigPluginItemDto {
            id: "seethrough-industrial-v3".to_owned(),
            name: "See-through v3".to_owned(),
            version: "3.0.0".to_owned(),
            kind: RigPluginKind::Decomposer,
            enabled: true,
            description: "31层".to_owned(),
            config: json!({
                "industrial_engine": "seethrough_cloud_v3",
                "default_max_dim": 1536
            }),
            has_command: false,
        };
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::PluginsLoaded(Ok(("D:/studio/rig-plugins".to_owned(), vec![v3_plugin.clone()]))),
        );
        // 加载插件不得静默切离 LocalFast；显式选择 IndustrialV3 后才关联插件并启用 1536
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);
        state.select_decompose_mode(DecomposeModeChoice::IndustrialV3);
        assert_eq!(state.decompose_mode, DecomposeModeChoice::IndustrialV3);
        assert_eq!(state.selected_decomposer_plugin_id, "seethrough-industrial-v3");
        assert_eq!(state.resolve_decompose_target_max_dim(), 1536);

        // 切换到 HybridCloud 应自动清掉 v3 插件选择，使 target_max_dim 回到 1024
        state.select_decompose_mode(DecomposeModeChoice::HybridCloud);
        assert_eq!(state.decompose_mode, DecomposeModeChoice::HybridCloud);
        assert!(state.selected_decomposer_plugin_id.is_empty());
        assert_eq!(state.resolve_decompose_target_max_dim(), 1024);

        // 切回 IndustrialV3 重新自动绑定 v3 插件，再通过 PluginToggled 禁用之 -> 必须清空选中插件 ID 并回退 LocalFast
        state.select_decompose_mode(DecomposeModeChoice::IndustrialV3);
        assert_eq!(state.selected_decomposer_plugin_id, "seethrough-industrial-v3");
        let mut disabled_v3 = v3_plugin;
        disabled_v3.enabled = false;
        state.decompose_mode_user_locked = false;
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::PluginToggled(Ok(disabled_v3)),
        );
        assert!(
            state.selected_decomposer_plugin_id.is_empty(),
            "disabling selected decomposer plugin must clear selected_decomposer_plugin_id"
        );
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);

        // 显式禁用 v3 插件后，即使存在支持云端编辑的 profile，draw() 也不应把模式强行切回云端模式
        let ctx = egui::Context::default();
        let profiles = vec![sync_profile];
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &profiles);
            });
        });
        assert_eq!(
            state.decompose_mode,
            DecomposeModeChoice::LocalFast,
            "draw() must not force cloud decompose mode when user has not opted in"
        );

        // 切回“自动首选”渠道应同时清空 decompose_model
        state.selected_profile_id = "sync-cloud".to_owned();
        state.decompose_model = "gpt-image-2.6-sunburst".to_owned();
        state.select_decompose_profile_auto();
        assert!(state.selected_profile_id.is_empty());
        assert!(state.decompose_model.is_empty());
    }

    #[test]
    fn soulrig_v4_soft_ik_gestures_gaze_preserve_ambient_and_industrial_v4_controls() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        let (doc, _, _) = studio_rig::create_demo_rig("SoulRig v4 联调测试", None).unwrap();
        state.install_document(doc);

        // 1. 13 套动作含 heart_hands / point_explain / gentle_stretch，且播动作时不吞噬鼠标追视
        let clips = builtin_motion_clips();
        assert_eq!(clips.len(), 13);
        let heart = clips
            .iter()
            .find(|c| c.id == "heart_hands")
            .expect("v4 heart_hands clip")
            .clone();
        assert!(clips.iter().any(|c| c.id == "point_explain"));
        assert!(clips.iter().any(|c| c.id == "gentle_stretch"));

        state.gaze_follow_enabled = true;
        state.behavior.set_look_target(0.85, -0.45);
        state.play_motion_clip(heart);

        let mut sim_t = 0.0_f64;
        for _ in 0..25 {
            sim_t += 1.0 / 60.0;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(sim_t),
                    ..Default::default()
                },
                |ctx| {
                    let _ = state.step_and_evaluate(ctx, &audio);
                },
            );
        }
        let gaze_x = state
            .runtime
            .params
            .get(PARAM_EYE_BALL_X)
            .copied()
            .unwrap_or(0.0);
        assert!(
            gaze_x > 0.35,
            "playing v4 motion must NOT swallow mouse gaze tracking, got ParamEyeBallX={gaze_x}"
        );

        // 2. Soft-IK 拖手写参 + 归位平滑收敛
        state.motion_player.stop(0.0);
        state.soft_ik_enabled = true;
        state.apply_soft_ik_target(IkArmSide::Left, 0.55, 0.45, 1.0);
        assert!((state.base_params[PARAM_ARM_L_IK_WEIGHT] - 1.0).abs() < 1e-4);
        state.reset_arms_and_ik();
        assert!(state.ik_returning_l && state.ik_returning_r);
        for _ in 0..90 {
            sim_t += 1.0 / 60.0;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(sim_t),
                    ..Default::default()
                },
                |ctx| {
                    let _ = state.step_and_evaluate(ctx, &audio);
                },
            );
            if !state.ik_returning_l && !state.ik_returning_r {
                break;
            }
        }
        assert!(!state.ik_returning_l && !state.ik_returning_r);
        assert!(state.base_params[PARAM_ARM_L_IK_WEIGHT].abs() < 1e-4);

        // 3. 6 套手势 80ms 挤压拉伸过渡（左/右独立与联动）
        state.gesture_hand_scope = GestureHandScope::Left;
        state.trigger_hand_gesture(2); // 比心
        assert!(state.gesture_l.is_transitioning());
        assert_eq!(state.gesture_target_l, 2);
        assert_eq!(state.gesture_target_r, 0);
        for _ in 0..15 {
            sim_t += 1.0 / 60.0;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(sim_t),
                    ..Default::default()
                },
                |ctx| {
                    let _ = state.step_and_evaluate(ctx, &audio);
                },
            );
        }
        assert!(!state.gesture_l.is_transitioning());
        let gl_final = state
            .runtime
            .params
            .get(PARAM_HAND_L_GESTURE)
            .copied()
            .unwrap_or(0.0);
        assert!((gl_final - 2.0).abs() < 1e-3, "got {gl_final}");

        // 4. 4 档环境光色乘配置非中性验证
        assert!(AmbientLightPreset::Natural.to_config().is_neutral());
        for p in [
            AmbientLightPreset::Moonlight,
            AmbientLightPreset::CyanMorning,
            AmbientLightPreset::ObsidianCool,
        ] {
            assert!(!p.to_config().is_neutral());
        }
        state.set_ambient_preset(AmbientLightPreset::Moonlight);
        assert_eq!(state.ambient_preset, AmbientLightPreset::Moonlight);

        // 5. industrial_v4 插件自动识别（指向 soulrig_v4_industrial_decomposer.py，无硬编码私密路径）
        let v4_plugin = RigPluginItemDto {
            id: "soulrig-industrial-v4".to_owned(),
            name: "SoulRig v4 60-80层工业拆层引擎".to_owned(),
            version: "4.0.0".to_owned(),
            kind: RigPluginKind::Decomposer,
            enabled: true,
            description: "60-80层 + 球形关节 + 6套手势".to_owned(),
            config: json!({
                "industrial_engine": "soulrig_v4",
                "decomposer_script": "scripts/soulrig_v4_industrial_decomposer.py",
                "default_max_dim": 1536
            }),
            has_command: false,
        };
        assert!(is_industrial_v4_plugin(&v4_plugin));
        assert!(!is_industrial_v3_plugin(&v4_plugin));
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::PluginsLoaded(Ok(("plugins".to_owned(), vec![v4_plugin]))),
        );
        // 加载 v4 插件仅记录提示，绝不静默升级默认拆层模式；用户主动切换后才绑定 v4 插件
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);
        assert!(state.available_industrial_plugin_hint.is_some());
        state.select_decompose_mode(DecomposeModeChoice::IndustrialV4);
        assert_eq!(state.decompose_mode, DecomposeModeChoice::IndustrialV4);
        assert_eq!(state.selected_decomposer_plugin_id, "soulrig-industrial-v4");
        assert_eq!(state.decompose_mode.api_value(), "industrial_v4");
    }

    #[test]
    fn a1_default_decompose_mode_is_local_fast_and_never_silently_upgrades_to_cloud() {
        use crate::api::ModelCapabilities;

        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, _rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;

        // 1. 新建 RigStudioState 默认拆层模式必须为纯本地免费的 LocalFast
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);
        assert!(!state.decompose_mode.uses_cloud());
        assert!(!state.cloud_upload_session_approved);
        assert!(state.pending_cloud_action.is_none());

        // 2. 加载已启用的 v4 与 v3 工业插件 + 支持云端编辑的 profile 并跑一帧 draw()，
        //    仍必须保持 LocalFast，绝不静默切到任何云端模式
        let v4_plugin = RigPluginItemDto {
            id: "soulrig-industrial-v4".to_owned(),
            name: "SoulRig v4 工业拆层引擎".to_owned(),
            version: "4.0.0".to_owned(),
            kind: RigPluginKind::Decomposer,
            enabled: true,
            description: "v4".to_owned(),
            config: json!({ "industrial_engine": "soulrig_v4", "default_max_dim": 1536 }),
            has_command: false,
        };
        state.handle_rig_reply(
            "http://127.0.0.1:47321",
            BgReply::PluginsLoaded(Ok(("plugins".to_owned(), vec![v4_plugin]))),
        );
        assert_eq!(state.decompose_mode, DecomposeModeChoice::LocalFast);
        assert_eq!(
            state.available_industrial_plugin_hint.as_deref(),
            Some("SoulRig v4 工业拆层引擎")
        );

        let mut cloud_profile = Profile {
            id: "cloud-edit".to_owned(),
            label: "Cloud Edit".to_owned(),
            provider: "openai-compat".to_owned(),
            model: "gpt-image-edit".to_owned(),
            credential_configured: Some(true),
            ..Default::default()
        };
        cloud_profile.models.insert(
            "gpt-image-edit".to_owned(),
            ModelCapabilities {
                edit_support: true,
                edit_format: Some("openaiMultipart".to_owned()),
                ..Default::default()
            },
        );
        let cloud_profiles = vec![cloud_profile];
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                state.draw(ui, "http://127.0.0.1:47321", &audio, &cloud_profiles);
            });
        });
        assert_eq!(
            state.decompose_mode,
            DecomposeModeChoice::LocalFast,
            "draw() must never silently upgrade LocalFast to cloud decompose modes"
        );
    }

    #[test]
    fn a1_cloud_consent_dialog_blocks_until_confirmed_supports_cancel_and_session_remember() {
        let dir = std::env::temp_dir().join(format!(
            "soulrig_a1_consent_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_png = dir.join("sample.png");
        std::fs::write(&fake_png, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();

        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let audio = NativeAudioEngine::new();
        let (tx, rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;
        let ctx = egui::Context::default();

        // 1. 触发三种云端拆层模式时均必须被确认弹窗拦截，不启动拆层、不发送请求；取消后清空待提交状态
        for cloud_mode in [
            DecomposeModeChoice::HybridCloud,
            DecomposeModeChoice::IndustrialV3,
            DecomposeModeChoice::IndustrialV4,
        ] {
            state.select_decompose_mode(cloud_mode);
            state.submit_decompose_image(Some(&ctx), "http://127.0.0.1:47321", &fake_png);
            assert!(
                matches!(
                    state.pending_cloud_action,
                    Some(PendingCloudAction::DecomposeImage { mode, .. }) if mode == cloud_mode
                ),
                "mode {cloud_mode:?} must be held in pending_cloud_action before confirmation"
            );
            assert!(!state.decompose_in_flight);
            assert!(rx.try_recv().is_err());

            // 渲染弹窗一帧确保 UI 无 panic
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                state.draw_cloud_consent_dialog(ctx);
            });

            // 取消必须彻底清空待提交状态且不发任何请求
            state.cancel_pending_cloud_action();
            assert!(state.pending_cloud_action.is_none());
            assert!(!state.decompose_in_flight);
            assert!(!state.cloud_upload_session_approved);
            assert!(rx.try_recv().is_err());
        }

        // 2. 工位 ② 云端 I2V 提交同样受确认弹窗拦截：取消清空，确认后才入队 BgRequest::AvLoopSubmitI2v
        state.avloop_frame_job_id = "job-001".to_owned();
        state.avloop_frame_asset_id = "asset-001".to_owned();
        state.request_avloop_i2v(Some(&ctx), "http://127.0.0.1:47321", &[]);
        assert!(matches!(
            state.pending_cloud_action,
            Some(PendingCloudAction::AvLoopSubmitI2v { .. })
        ));
        assert!(rx.try_recv().is_err());

        state.cancel_pending_cloud_action();
        assert!(state.pending_cloud_action.is_none());
        assert!(rx.try_recv().is_err());

        // 再次发起并勾选「本次会话不再提醒」后确认放行
        state.request_avloop_i2v(Some(&ctx), "http://127.0.0.1:47321", &[]);
        assert!(state.pending_cloud_action.is_some());
        state.cloud_consent_remember_checked = true;
        assert!(state.confirm_pending_cloud_action(Some(&ctx)));
        assert!(state.pending_cloud_action.is_none());
        assert!(state.cloud_upload_session_approved);
        assert!(matches!(
            rx.try_recv().expect("confirmed I2V must enqueue BgRequest"),
            BgRequest::AvLoopSubmitI2v { .. }
        ));

        // 3. 已勾选本次会话不再提醒后，同会话再次发起云端 I2V 直接放行不再弹窗
        state.request_avloop_i2v(Some(&ctx), "http://127.0.0.1:47321", &[]);
        assert!(state.pending_cloud_action.is_none());
        assert!(matches!(
            rx.try_recv().expect("session-approved I2V must enqueue directly"),
            BgRequest::AvLoopSubmitI2v { .. }
        ));

        // 4. 复位会话授权后，纯本地 LocalFast 绝不弹窗，直接进入本地拆层线程
        state.cloud_upload_session_approved = false;
        state.select_decompose_mode(DecomposeModeChoice::LocalFast);
        let missing_png = dir.join("missing_local.png");
        state.submit_decompose_image(Some(&ctx), "http://127.0.0.1:47321", &missing_png);
        assert!(state.pending_cloud_action.is_none());
        assert!(state.decompose_in_flight);
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.decompose_in_flight && Instant::now() < deadline {
            state.poll("http://127.0.0.1:47321", &audio);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!state.decompose_in_flight);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v43_three_workstations_verify_backdrops_and_honest_psd_banner() {
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let state = RigStudioState::new(false, creds);
        // 默认主推工位 ① MicroMotion 与 #080B12 深黑验边底
        assert_eq!(state.workstation, RigWorkstation::MicroMotion);
        assert_eq!(state.stage_backdrop, StageBackdrop::ObsidianDark);
        assert_eq!(
            StageBackdrop::ObsidianDark.rgb_color(),
            Color32::from_rgb(0x08, 0x0B, 0x12)
        );
        assert_eq!(
            StageBackdrop::XuanPaper.rgb_color(),
            Color32::from_rgb(0xF4, 0xF1, 0xEA)
        );

        let titles: Vec<&str> = RigWorkstation::ALL.iter().map(|w| w.pill_title()).collect();
        assert_eq!(
            titles,
            vec![
                "① 精品微动立绘 (主推 · 保原画)",
                "② 透明循环视频舞台",
                "③ PSD 80层初稿拆分台",
            ]
        );
        assert!(PSD_DRAFT_HONEST_BANNER.contains("Photoshop / Inochi Creator / Live2D Cubism"));
        assert!(PSD_DRAFT_HONEST_BANNER.contains("不建议未经精修直接作为高定成品"));
        assert!(DECOMPOSE_REQUEST_TIMEOUT_SECS >= 600);
    }

    #[test]
    fn phase1b_semantics_categorized_sliders_25d_lighting_and_semantic_rebind() {
        // 1. 精细语义下拉完整覆盖 102 项核心部位（含猫耳/猫尾/三层裙边与精细发丝/眼睑/唇齿/球形关节）
        assert_eq!(ALL_SEMANTIC_PARTS.len(), 102);
        for must_have in [
            SemanticPart::CatEarLeft,
            SemanticPart::CatEarRight,
            SemanticPart::TailTip,
            SemanticPart::SkirtRuffleOuter,
            SemanticPart::HairFrontCenter,
            SemanticPart::HairFrontLeft,
            SemanticPart::HairBackCenter,
            SemanticPart::HairSideInnerLeft,
            SemanticPart::HairSideOuterRight,
            SemanticPart::Ahoge,
            SemanticPart::HairShadow,
            SemanticPart::AccessoryChain,
            SemanticPart::NeckShadow,
            SemanticPart::ShoulderCapLeft,
            SemanticPart::SleeveCuffRight,
            SemanticPart::ArmWristLeft,
            SemanticPart::HandRight,
            SemanticPart::EyeScleraShadowLeft,
            SemanticPart::EyePupilRight,
            SemanticPart::EyeLashLowerLeft,
            SemanticPart::EyelidSkinUpperRight,
            SemanticPart::EyelidSkinLowerLeft,
            SemanticPart::EyelidCreaseRight,
            SemanticPart::MouthUpperSkin,
            SemanticPart::MouthLowerSkin,
            SemanticPart::TeethUpper,
            SemanticPart::TeethLower,
        ] {
            assert!(
                ALL_SEMANTIC_PARTS.contains(&must_have),
                "ALL_SEMANTIC_PARTS missing {:?}",
                must_have
            );
        }
        assert_eq!(
            semantic_part_with_side(SemanticPart::HairFrontLeft, "R"),
            SemanticPart::HairFrontRight
        );

        // 2. 4 分类参数滑块面板完整覆盖头部/五官/躯干手臂/物理输出
        assert_eq!(ParamSliderCategory::ALL.len(), 4);
        let total_sliders: usize = ParamSliderCategory::ALL
            .iter()
            .map(|c| c.sliders().len())
            .sum();
        assert!(total_sliders >= 50, "expected >= 50 categorized sliders, got {total_sliders}");

        // 3. 2.5D 光影配置 + 语义重绑触发 + 1080x720 四分类无 panic 渲染
        let creds: Arc<dyn CredentialProvider> = Arc::new(DummyCreds);
        let mut state = RigStudioState::new(false, creds);
        let (tx, rx) = mpsc::channel::<BgRequest>();
        state.bg_tx = tx;
        let (doc, _, _) = studio_rig::create_demo_rig("Phase 1B 2.5D 验证", None).unwrap();
        let pid = doc.id.clone();
        state.install_document(doc);
        assert!(state.material_25d.enabled);
        assert!(state.material_25d.isolated_groups_enabled);
        assert_eq!(state.semantic_dirty_layers, 0);

        state.semantic_dirty_layers = 2;
        state.apply_semantic_changes_and_rebind("http://127.0.0.1:47321");
        assert_eq!(state.semantic_dirty_layers, 0);
        match rx.try_recv().expect("apply_semantic_changes_and_rebind must enqueue AutoRig") {
            BgRequest::AutoRig { project_id, .. } => assert_eq!(project_id, pid),
            _ => panic!("expected BgRequest::AutoRig"),
        }

        let audio = NativeAudioEngine::new();
        let ctx = egui::Context::default();
        for cat in ParamSliderCategory::ALL {
            state.param_category = cat;
            let out = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1080.0, 720.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        state.draw(ui, "http://127.0.0.1:47321", &audio, &[]);
                    });
                },
            );
            assert!(!out.shapes.is_empty());
        }
        assert!(state.cpu_preview_tex.is_some());
    }
}
