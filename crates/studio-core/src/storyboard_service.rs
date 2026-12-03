use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use studio_api::{
    KenBurnsMotion, VideoAudioClip, VideoCanvasSpec, VideoEffect, VideoFilterPreset,
    VideoTextOverlay, VideoTransition, VideoTransitionKind,
};
use thiserror::Error;
use uuid::Uuid;

use crate::StudioCore;
use crate::midi_service::{MidiProjectCreateRequest, MidiService, MidiServiceError};
use crate::video_service::{
    VideoEdit, VideoService, VideoServiceError, compute_timeline_layout,
};

const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 720;
const DEFAULT_FPS: u32 = 30;
const DEFAULT_STYLE_PRESET: &str = "moonlight_cinema";

const MAX_TITLE_CHARS: usize = 120;
const MAX_SCRIPT_CHARS: usize = 20_000;
const MAX_SHOT_TITLE_CHARS: usize = 120;
const MAX_SHOT_PROMPT_CHARS: usize = 2000;
const MAX_SHOT_NARRATION_CHARS: usize = 500;
const MAX_TARGET_SHOTS: usize = 24;
const MAX_STORED_SHOTS: usize = 64;
const MIN_SHOT_DURATION_MS: u64 = 500;
const MAX_SHOT_DURATION_MS: u64 = 60_000;
const PLANNED_MIN_DURATION_MS: u64 = 2400;
const PLANNED_MAX_DURATION_MS: u64 = 6500;
const CHARS_PER_SECOND: f64 = 4.5;

const KEN_BURNS_CYCLE: [&str; 4] = ["zoom-in", "pan-right", "zoom-out", "pan-left"];

#[derive(Debug, Error)]
pub enum StoryboardServiceError {
    #[error("分镜工程不存在: {0}")]
    NotFound(String),
    #[error("分镜请求无效: {0}")]
    InvalidRequest(String),
    #[error("分镜数据库错误: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("分镜 I/O 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("分镜 JSON 序列化错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("图库读取错误: {0}")]
    Gallery(String),
    #[error("视频装配错误: {0}")]
    Video(#[from] VideoServiceError),
    #[error("MIDI 配乐错误: {0}")]
    Midi(#[from] MidiServiceError),
    #[error("分镜服务锁已损坏")]
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryboardShotKind {
    HtmlTitle,
    ImageKenBurns,
    AiVideo,
    HtmlOutro,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardShot {
    pub id: String,
    pub index: usize,
    pub title: String,
    pub kind: StoryboardShotKind,
    pub visual_prompt: String,
    pub narration: String,
    pub duration_ms: u64,
    /// "zoom-in" | "zoom-out" | "pan-left" | "pan-right" | "none"
    pub ken_burns: String,
    /// "fade" | "dissolve" | "smoothleft" | "wipeleft" | "none"
    pub transition: String,
    #[serde(default)]
    pub html_template_id: Option<String>,
    #[serde(default)]
    pub gallery_job_id: Option<String>,
    #[serde(default)]
    pub gallery_asset_id: Option<String>,
    /// "planned" | "asset_ready" | "assembled"
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardProject {
    pub id: String,
    pub title: String,
    pub script: String,
    pub style_preset: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub bgm_template_id: Option<String>,
    pub shots: Vec<StoryboardShot>,
    #[serde(default)]
    pub linked_video_project_id: Option<String>,
    #[serde(default)]
    pub linked_midi_project_id: Option<String>,
    pub total_duration_ms: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardCreateRequest {
    pub title: String,
    pub script: String,
    #[serde(default)]
    pub style_preset: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub bgm_template_id: Option<String>,
    #[serde(default)]
    pub target_shots: Option<usize>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardUpdateRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub style_preset: Option<String>,
    #[serde(default)]
    pub bgm_template_id: Option<String>,
    #[serde(default)]
    pub shots: Option<Vec<StoryboardShot>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardAssembleResult {
    pub storyboard: StoryboardProject,
    pub video_project_id: String,
    pub midi_project_id: Option<String>,
    pub assembled_clips: usize,
    pub assembled_overlays: usize,
    pub bgm_attached: bool,
    pub beat_markers_ms: Vec<u64>,
}

#[derive(Clone, Debug)]
struct StyleProfile {
    prompt_suffix: &'static str,
    intro_template_id: &'static str,
    outro_template_id: &'static str,
    transition_cycle: [&'static str; 3],
    effects: VideoEffect,
    subtitle_style: &'static str,
    subtitle_color: &'static str,
    subtitle_bg: Option<&'static str>,
    subtitle_font_size: u32,
    subtitle_y_ratio: f32,
}

fn resolve_style_profile(style_preset: &str) -> StyleProfile {
    let key = style_preset.trim().to_ascii_lowercase().replace('-', "_");
    match key.as_str() {
        "cyber_pulse" | "cyber" => StyleProfile {
            prompt_suffix: "赛博霓虹青品撞色，高反差镜面反射，雨夜辉光，广角动感电影构图，精致光影细节",
            intro_template_id: "cyber-glitch-title",
            outro_template_id: "neon-audio-spectrum",
            transition_cycle: ["smoothleft", "wipeleft", "dissolve"],
            effects: VideoEffect {
                preset: VideoFilterPreset::Cyber,
                contrast: 1.14,
                saturation: 1.22,
                vignette: 0.18,
                ..VideoEffect::default()
            },
            subtitle_style: "kinetic",
            subtitle_color: "#7CF7FF",
            subtitle_bg: Some("#07081ACC"),
            subtitle_font_size: 48,
            subtitle_y_ratio: 0.82,
        },
        "film_orange" | "film_vlog" | "cinematic" => StyleProfile {
            prompt_suffix: "青橙电影感调色，黄金时刻暖调高光，浅景深宽银幕光斑，温暖纪实摄影质感",
            intro_template_id: "split-chapter-card",
            outro_template_id: "moonlight-credits",
            transition_cycle: ["fade", "dissolve", "smoothleft"],
            effects: VideoEffect {
                preset: VideoFilterPreset::Cinematic,
                contrast: 1.08,
                saturation: 1.04,
                vignette: 0.28,
                ..VideoEffect::default()
            },
            subtitle_style: "title",
            subtitle_color: "#FFF2DC",
            subtitle_bg: Some("#18120CB0"),
            subtitle_font_size: 46,
            subtitle_y_ratio: 0.82,
        },
        "vintage_film" | "vintage_archive" | "vintage" => StyleProfile {
            prompt_suffix: "复古 35mm 暖褐胶片颗粒，柔焦光晕，怀旧柔暗角，影像手账质感",
            intro_template_id: "butterfly-lower-third",
            outro_template_id: "moonlight-credits",
            transition_cycle: ["wipeleft", "fade", "dissolve"],
            effects: VideoEffect {
                preset: VideoFilterPreset::Vintage,
                contrast: 1.05,
                saturation: 0.88,
                vignette: 0.35,
                ..VideoEffect::default()
            },
            subtitle_style: "badge",
            subtitle_color: "#FFE8C2",
            subtitle_bg: Some("#261B12CC"),
            subtitle_font_size: 38,
            subtitle_y_ratio: 0.85,
        },
        "monochrome_art" | "monochrome" | "bw" => StyleProfile {
            prompt_suffix: "高反差黑白银盐摄影，雕塑性明暗层次，极简画册构图，细腻胶片颗粒",
            intro_template_id: "moonlight-intro",
            outro_template_id: "moonlight-credits",
            transition_cycle: ["fade", "dissolve", "fade"],
            effects: VideoEffect {
                preset: VideoFilterPreset::Bw,
                contrast: 1.18,
                saturation: 0.0,
                vignette: 0.32,
                ..VideoEffect::default()
            },
            subtitle_style: "title",
            subtitle_color: "#FFFFFF",
            subtitle_bg: Some("#0A0A0AB0"),
            subtitle_font_size: 46,
            subtitle_y_ratio: 0.84,
        },
        _ => StyleProfile {
            prompt_suffix: "月光电影清冷青紫调色，柔焦逆光，细腻体积雾，银蓝暗部层次，宽银幕电影摄影质感",
            intro_template_id: "moonlight-intro",
            outro_template_id: "moonlight-credits",
            transition_cycle: ["dissolve", "fade", "smoothleft"],
            effects: VideoEffect {
                preset: VideoFilterPreset::Moonlight,
                contrast: 1.06,
                saturation: 1.08,
                vignette: 0.22,
                ..VideoEffect::default()
            },
            subtitle_style: "subtitle",
            subtitle_color: "#F4F6FF",
            subtitle_bg: Some("#0B1028B8"),
            subtitle_font_size: 42,
            subtitle_y_ratio: 0.84,
        },
    }
}

/// 智能拆镜算法：将中英文灵感或脚本文本自动拆解为结构化电影分镜流。
///
/// - 第 1 镜：片头 HTML 动效标题卡（`HtmlTitle`）与开场旁白；
/// - 中段各镜：融入景别与风格基调的 `visual_prompt`、对应旁白、按约 4.5 字/秒（钳位 `2400..=6500ms`）估算时长、
///   交替 Ken Burns 运镜（`zoom-in`/`pan-right`/`zoom-out`/`pan-left`）与丝滑转场；
/// - 尾镜：优雅收束落款镜头（`HtmlOutro`）与致谢台词。
pub fn plan_shots_from_script(
    title: &str,
    script: &str,
    style_preset: &str,
    target_shots: usize,
) -> Vec<StoryboardShot> {
    let safe_title = clean_inline_text(title);
    let display_title = if safe_title.is_empty() {
        "未命名光影短片".to_owned()
    } else {
        truncate_chars(&safe_title, 48)
    };
    let style = resolve_style_profile(style_preset);
    let raw_units = split_script_into_units(script);

    let total_shots = if target_shots == 0 {
        // 自动决策：片头 + 正文（1..=6）+ 片尾，默认 3..=8 镜
        if raw_units.is_empty() {
            4
        } else {
            (raw_units.len() + 2).clamp(3, 8)
        }
    } else {
        target_shots.clamp(1, MAX_TARGET_SHOTS)
    };

    if total_shots == 1 {
        let narration = if raw_units.is_empty() {
            display_title.clone()
        } else {
            truncate_chars(&raw_units.join(" "), MAX_SHOT_NARRATION_CHARS)
        };
        let duration_ms = estimate_shot_duration_ms(&narration);
        return vec![StoryboardShot {
            id: Uuid::new_v4().to_string(),
            index: 0,
            title: format!("主镜头 · {display_title}"),
            kind: StoryboardShotKind::ImageKenBurns,
            visual_prompt: build_visual_prompt("全景建立镜头，缓慢推进构图", &narration, &style),
            narration,
            duration_ms,
            ken_burns: KEN_BURNS_CYCLE[0].to_owned(),
            transition: "none".to_owned(),
            html_template_id: None,
            gallery_job_id: None,
            gallery_asset_id: None,
            status: "planned".to_owned(),
        }];
    }

    if total_shots == 2 {
        let intro_text = raw_units
            .first()
            .cloned()
            .unwrap_or_else(|| format!("{display_title} · 序幕开启"));
        let outro_text = if raw_units.len() >= 2 {
            raw_units[1..].join(" ")
        } else {
            format!("{display_title} · 谨献此刻光影")
        };
        let intro_narration = truncate_chars(&intro_text, MAX_SHOT_NARRATION_CHARS);
        let outro_narration = truncate_chars(&outro_text, MAX_SHOT_NARRATION_CHARS);
        return vec![
            StoryboardShot {
                id: Uuid::new_v4().to_string(),
                index: 0,
                title: format!("片头 · {display_title}"),
                kind: StoryboardShotKind::HtmlTitle,
                visual_prompt: build_visual_prompt(
                    "电影片头主视觉，居中标题留白构图，柔和前景光斑",
                    &intro_narration,
                    &style,
                ),
                duration_ms: estimate_shot_duration_ms(&intro_narration),
                narration: intro_narration,
                ken_burns: KEN_BURNS_CYCLE[0].to_owned(),
                transition: "none".to_owned(),
                html_template_id: Some(style.intro_template_id.to_owned()),
                gallery_job_id: None,
                gallery_asset_id: None,
                status: "planned".to_owned(),
            },
            StoryboardShot {
                id: Uuid::new_v4().to_string(),
                index: 1,
                title: "尾声 · 落款致谢".to_owned(),
                kind: StoryboardShotKind::HtmlOutro,
                visual_prompt: build_visual_prompt(
                    "缓拉远景收束镜头，大气留白与片尾落款光晕",
                    &outro_narration,
                    &style,
                ),
                duration_ms: estimate_shot_duration_ms(&outro_narration),
                narration: outro_narration,
                ken_burns: KEN_BURNS_CYCLE[1].to_owned(),
                transition: "fade".to_owned(),
                html_template_id: Some(style.outro_template_id.to_owned()),
                gallery_job_id: None,
                gallery_asset_id: None,
                status: "planned".to_owned(),
            },
        ];
    }

    // total_shots >= 3：片头 (1) + 正文 (total_shots - 2) + 片尾 (1)
    let body_count = total_shots - 2;
    let (intro_narration, body_units, outro_narration) =
        allocate_script_segments(&display_title, &raw_units, body_count);

    let mut shots = Vec::with_capacity(total_shots);

    // 第 1 镜：片头 HTML 动效卡
    let intro_clean = truncate_chars(&intro_narration, MAX_SHOT_NARRATION_CHARS);
    shots.push(StoryboardShot {
        id: Uuid::new_v4().to_string(),
        index: 0,
        title: format!("片头 · {display_title}"),
        kind: StoryboardShotKind::HtmlTitle,
        visual_prompt: build_visual_prompt(
            "电影开场主视觉，大景深建立镜头，中央标题留白与柔和光束",
            &intro_clean,
            &style,
        ),
        duration_ms: estimate_shot_duration_ms(&intro_clean),
        narration: intro_clean,
        ken_burns: KEN_BURNS_CYCLE[0].to_owned(),
        transition: "none".to_owned(),
        html_template_id: Some(style.intro_template_id.to_owned()),
        gallery_job_id: None,
        gallery_asset_id: None,
        status: "planned".to_owned(),
    });

    // 中段分镜
    const CAMERA_GRAMMARS: [&str; 5] = [
        "宽银幕全景建立镜头，层叠前景与远景空间纵深",
        "中景情绪叙事构图，三分法主体突出，柔美背景虚化",
        "电影特写质感镜头，捕捉细微光影流动与材质纹理",
        "低机位轻仰拍张力视角，戏剧化轮廓逆光",
        "侧逆光平移跟随构图，细腻空气透视与情绪升华",
    ];
    const SCENE_LABELS: [&str; 5] = ["场景铺陈", "情节推进", "情绪特写", "张力转折", "高潮凝视"];

    for (body_idx, segment) in body_units.into_iter().enumerate() {
        let shot_index = body_idx + 1;
        let narration = truncate_chars(&segment, MAX_SHOT_NARRATION_CHARS);
        let duration_ms = estimate_shot_duration_ms(&narration);
        let grammar = CAMERA_GRAMMARS[body_idx % CAMERA_GRAMMARS.len()];
        let scene_label = SCENE_LABELS[body_idx % SCENE_LABELS.len()];
        let kind = if looks_highly_dynamic(&narration) {
            StoryboardShotKind::AiVideo
        } else {
            StoryboardShotKind::ImageKenBurns
        };
        let ken_burns = KEN_BURNS_CYCLE[shot_index % KEN_BURNS_CYCLE.len()].to_owned();
        let transition = style.transition_cycle[body_idx % style.transition_cycle.len()].to_owned();

        shots.push(StoryboardShot {
            id: Uuid::new_v4().to_string(),
            index: shot_index,
            title: format!("第 {shot_index} 镜 · {scene_label}"),
            kind,
            visual_prompt: build_visual_prompt(grammar, &narration, &style),
            narration,
            duration_ms,
            ken_burns,
            transition,
            html_template_id: None,
            gallery_job_id: None,
            gallery_asset_id: None,
            status: "planned".to_owned(),
        });
    }

    // 尾镜：优雅收束镜头
    let outro_index = total_shots - 1;
    let outro_clean = truncate_chars(&outro_narration, MAX_SHOT_NARRATION_CHARS);
    shots.push(StoryboardShot {
        id: Uuid::new_v4().to_string(),
        index: outro_index,
        title: "尾声 · 落款致谢".to_owned(),
        kind: StoryboardShotKind::HtmlOutro,
        visual_prompt: build_visual_prompt(
            "缓拉远景收束镜头，静谧留白与柔和渐隐余韵",
            &outro_clean,
            &style,
        ),
        duration_ms: estimate_shot_duration_ms(&outro_clean),
        narration: outro_clean,
        ken_burns: KEN_BURNS_CYCLE[outro_index % KEN_BURNS_CYCLE.len()].to_owned(),
        transition: "fade".to_owned(),
        html_template_id: Some(style.outro_template_id.to_owned()),
        gallery_job_id: None,
        gallery_asset_id: None,
        status: "planned".to_owned(),
    });

    shots
}

fn split_script_into_units(script: &str) -> Vec<String> {
    let mut units = Vec::new();
    for raw_line in script.lines() {
        let line = clean_inline_text(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut current = String::new();
        for ch in line.chars() {
            current.push(ch);
            if matches!(ch, '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';') {
                let piece = current.trim();
                if !piece.is_empty() {
                    units.push(piece.to_owned());
                }
                current.clear();
            }
        }
        let tail = current.trim();
        if !tail.is_empty() {
            units.push(tail.to_owned());
        }
    }
    units
}

fn split_by_clauses(units: &[String]) -> Vec<String> {
    let mut clauses = Vec::new();
    for unit in units {
        let mut current = String::new();
        for ch in unit.chars() {
            current.push(ch);
            if matches!(ch, '，' | '、' | ',' | '：' | ':') && current.chars().count() >= 6 {
                let piece = current.trim();
                if !piece.is_empty() {
                    clauses.push(piece.to_owned());
                }
                current.clear();
            }
        }
        let tail = current.trim();
        if !tail.is_empty() {
            clauses.push(tail.to_owned());
        }
    }
    clauses
}

fn allocate_script_segments(
    display_title: &str,
    raw_units: &[String],
    body_count: usize,
) -> (String, Vec<String>, String) {
    if raw_units.is_empty() {
        let intro = format!("{display_title} · 光影序幕");
        let outro = format!("{display_title} · 感谢观看");
        let body = (0..body_count)
            .map(|idx| match idx % 3 {
                0 => format!("{display_title}：晨昏光影缓缓展开，世界在镜头前苏醒。"),
                1 => format!("{display_title}：聚焦细节与情绪律动，捕捉流动的瞬间。"),
                _ => format!("{display_title}：光束交汇，定格最具记忆点的画面。"),
            })
            .collect();
        return (intro, body, outro);
    }

    // 足够长时直接提取首尾句，避免片头与片尾台词空洞
    let (intro, middle_source, outro) = if raw_units.len() >= body_count + 2 {
        let intro = raw_units[0].clone();
        let outro = raw_units[raw_units.len() - 1].clone();
        let middle = raw_units[1..raw_units.len() - 1].to_vec();
        (intro, middle, outro)
    } else if raw_units.len() >= 2 && body_count == 1 {
        let intro = raw_units[0].clone();
        let middle = vec![raw_units[1].clone()];
        let outro = format!("{display_title} · 谨献此刻光影");
        (intro, middle, outro)
    } else {
        let intro = format!("{display_title} · 光影序幕");
        let outro = format!("{display_title} · 感谢观看");
        (intro, raw_units.to_vec(), outro)
    };

    let mut body = if middle_source.len() > body_count {
        merge_segments_evenly(&middle_source, body_count)
    } else if middle_source.len() < body_count {
        let expanded = split_by_clauses(&middle_source);
        if expanded.len() >= body_count {
            merge_segments_evenly(&expanded, body_count)
        } else {
            let mut filled = expanded;
            let beats = [
                "细节特写：捕捉光影在画面边缘缓缓流动。",
                "氛围铺展：空间层次渐次拉开，情绪悄然升温。",
                "镜头推进：聚焦主体神韵与质感瞬间。",
                "余韵延展：画面定格于静谧与张力交汇处。",
            ];
            let mut pad_idx = 0usize;
            while filled.len() < body_count {
                filled.push(format!("{display_title} · {}", beats[pad_idx % beats.len()]));
                pad_idx += 1;
            }
            filled
        }
    } else {
        middle_source
    };

    // 兜底保证每条正文非空
    for item in &mut body {
        if item.trim().is_empty() {
            *item = format!("{display_title} · 光影延展画面");
        }
    }

    (intro, body, outro)
}

fn merge_segments_evenly(segments: &[String], target: usize) -> Vec<String> {
    if target == 0 || segments.is_empty() {
        return Vec::new();
    }
    if segments.len() <= target {
        return segments.to_vec();
    }
    let mut merged = Vec::with_capacity(target);
    let total = segments.len();
    for bucket in 0..target {
        let start = bucket * total / target;
        let end = ((bucket + 1) * total / target).max(start + 1).min(total);
        merged.push(segments[start..end].join(" "));
    }
    merged
}

/// 按约 4.5 字/秒估算分镜朗读时长并钳位在 `2400..=6500ms`。
fn estimate_shot_duration_ms(narration: &str) -> u64 {
    let mut cjk_units = 0.0_f64;
    let mut pause_units = 0.0_f64;
    let mut ascii_word_count = 0usize;
    let mut in_ascii_word = false;

    for ch in narration.chars() {
        if ch.is_ascii_alphanumeric() {
            if !in_ascii_word {
                ascii_word_count += 1;
                in_ascii_word = true;
            }
        } else {
            in_ascii_word = false;
            if is_cjk_char(ch) {
                cjk_units += 1.0;
            } else if matches!(ch, '，' | '。' | '！' | '？' | '；' | '、' | ',' | '.' | '!' | '?' | ';')
            {
                pause_units += 0.35;
            }
        }
    }

    // 英文单词平均音节与口播耗时约等于 1.6 个中文汉字
    let effective_chars = cjk_units + (ascii_word_count as f64) * 1.6 + pause_units;
    let raw_ms = (effective_chars / CHARS_PER_SECOND * 1000.0).round() as u64;
    raw_ms.clamp(PLANNED_MIN_DURATION_MS, PLANNED_MAX_DURATION_MS)
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn looks_highly_dynamic(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CN_KEYWORDS: [&str; 10] = [
        "奔跑", "飞翔", "翻涌", "穿梭", "疾驰", "绽放", "飘落", "舞动", "海浪", "流星",
    ];
    const EN_KEYWORDS: [&str; 8] = [
        "running", "flying", "rushing", "exploding", "dancing", "drifting", "racing", "flowing",
    ];
    CN_KEYWORDS.iter().any(|kw| text.contains(kw))
        || EN_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn build_visual_prompt(camera_grammar: &str, scene: &str, style: &StyleProfile) -> String {
    let clean_scene = clean_inline_text(scene);
    let combined = if clean_scene.is_empty() {
        format!("{camera_grammar}，{}", style.prompt_suffix)
    } else {
        format!("{clean_scene}；{camera_grammar}，{}", style.prompt_suffix)
    };
    truncate_chars(&combined, MAX_SHOT_PROMPT_CHARS)
}

fn clean_inline_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if ch.is_control() {
            continue;
        } else {
            prev_space = ch == ' ';
            out.push(ch);
        }
    }
    out.trim().to_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

fn compute_total_duration_ms(shots: &[StoryboardShot]) -> u64 {
    shots
        .iter()
        .fold(0u64, |acc, shot| acc.saturating_add(shot.duration_ms))
}

fn normalize_ken_burns(raw: &str) -> Result<String, StoryboardServiceError> {
    let key = raw.trim().to_ascii_lowercase().replace('_', "-");
    let canonical = match key.as_str() {
        "" | "none" => "none",
        "zoom-in" | "zoomin" => "zoom-in",
        "zoom-out" | "zoomout" => "zoom-out",
        "pan-left" | "panleft" => "pan-left",
        "pan-right" | "panright" => "pan-right",
        _ => {
            return Err(StoryboardServiceError::InvalidRequest(format!(
                "不支持的运镜类型 kenBurns: {raw}"
            )));
        }
    };
    Ok(canonical.to_owned())
}

fn parse_ken_burns_motion(raw: &str) -> KenBurnsMotion {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "zoom-in" | "zoomin" => KenBurnsMotion::ZoomIn,
        "zoom-out" | "zoomout" => KenBurnsMotion::ZoomOut,
        "pan-left" | "panleft" => KenBurnsMotion::PanLeft,
        "pan-right" | "panright" => KenBurnsMotion::PanRight,
        _ => KenBurnsMotion::None,
    }
}

fn normalize_transition(raw: &str) -> Result<String, StoryboardServiceError> {
    let key = raw.trim().to_ascii_lowercase().replace(['_', '-'], "");
    let canonical = match key.as_str() {
        "" | "none" => "none",
        "fade" => "fade",
        "dissolve" => "dissolve",
        "smoothleft" => "smoothleft",
        "wipeleft" => "wipeleft",
        _ => {
            return Err(StoryboardServiceError::InvalidRequest(format!(
                "不支持的转场类型 transition: {raw}"
            )));
        }
    };
    Ok(canonical.to_owned())
}

fn parse_video_transition(raw: &str) -> Option<VideoTransition> {
    match raw.trim().to_ascii_lowercase().replace(['_', '-'], "").as_str() {
        "fade" => Some(VideoTransition {
            kind: VideoTransitionKind::Fade,
            duration_ms: 450,
        }),
        "dissolve" => Some(VideoTransition {
            kind: VideoTransitionKind::Dissolve,
            duration_ms: 500,
        }),
        "smoothleft" | "wipeleft" => Some(VideoTransition {
            kind: VideoTransitionKind::WipeLeft,
            duration_ms: 450,
        }),
        "wiperight" => Some(VideoTransition {
            kind: VideoTransitionKind::WipeRight,
            duration_ms: 450,
        }),
        "slideup" => Some(VideoTransition {
            kind: VideoTransitionKind::SlideUp,
            duration_ms: 450,
        }),
        "circleopen" => Some(VideoTransition {
            kind: VideoTransitionKind::CircleOpen,
            duration_ms: 500,
        }),
        "zoomin" => Some(VideoTransition {
            kind: VideoTransitionKind::ZoomIn,
            duration_ms: 350,
        }),
        _ => None,
    }
}

fn validate_title(raw: &str) -> Result<String, StoryboardServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoryboardServiceError::InvalidRequest(
            "分镜工程标题不能为空".into(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StoryboardServiceError::InvalidRequest(
            "分镜工程标题不能包含控制字符".into(),
        ));
    }
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        return Err(StoryboardServiceError::InvalidRequest(format!(
            "分镜工程标题长度不能超过 {MAX_TITLE_CHARS} 个字符"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_script(raw: &str) -> Result<String, StoryboardServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoryboardServiceError::InvalidRequest(
            "剧本内容不能为空".into(),
        ));
    }
    if trimmed.chars().count() > MAX_SCRIPT_CHARS {
        return Err(StoryboardServiceError::InvalidRequest(format!(
            "剧本长度不能超过 {MAX_SCRIPT_CHARS} 个字符"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_canvas(width: u32, height: u32, fps: u32) -> Result<(u32, u32, u32), StoryboardServiceError> {
    if !(64..=3840).contains(&width)
        || !(64..=3840).contains(&height)
        || width % 2 != 0
        || height % 2 != 0
    {
        return Err(StoryboardServiceError::InvalidRequest(
            "分镜画幅 width/height 必须为 64..=3840 之间的偶数".into(),
        ));
    }
    if !(10..=60).contains(&fps) {
        return Err(StoryboardServiceError::InvalidRequest(
            "分镜帧率 fps 必须在 10..=60 之间".into(),
        ));
    }
    Ok((width, height, fps))
}

fn validate_optional_template_id(
    raw: Option<String>,
    field_name: &str,
) -> Result<Option<String>, StoryboardServiceError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 80
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(StoryboardServiceError::InvalidRequest(format!(
            "{field_name} 只能包含字母、数字、下划线或连字符，且长度 <= 80"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_and_normalize_shots(
    mut shots: Vec<StoryboardShot>,
) -> Result<Vec<StoryboardShot>, StoryboardServiceError> {
    if shots.is_empty() {
        return Err(StoryboardServiceError::InvalidRequest(
            "分镜列表至少需要包含 1 个分镜".into(),
        ));
    }
    if shots.len() > MAX_STORED_SHOTS {
        return Err(StoryboardServiceError::InvalidRequest(format!(
            "分镜总数不能超过 {MAX_STORED_SHOTS}"
        )));
    }

    for (idx, shot) in shots.iter_mut().enumerate() {
        shot.index = idx;
        if shot.id.trim().is_empty() {
            shot.id = Uuid::new_v4().to_string();
        } else {
            shot.id = shot.id.trim().to_owned();
        }

        let clean_title = clean_inline_text(&shot.title);
        shot.title = if clean_title.is_empty() {
            format!("第 {} 镜", idx + 1)
        } else {
            truncate_chars(&clean_title, MAX_SHOT_TITLE_CHARS)
        };

        shot.visual_prompt = truncate_chars(&clean_inline_text(&shot.visual_prompt), MAX_SHOT_PROMPT_CHARS);
        shot.narration = truncate_chars(&clean_inline_text(&shot.narration), MAX_SHOT_NARRATION_CHARS);

        if !(MIN_SHOT_DURATION_MS..=MAX_SHOT_DURATION_MS).contains(&shot.duration_ms) {
            return Err(StoryboardServiceError::InvalidRequest(format!(
                "第 {} 镜时长 durationMs 必须在 {MIN_SHOT_DURATION_MS}..={MAX_SHOT_DURATION_MS} 毫秒之间",
                idx + 1
            )));
        }

        shot.ken_burns = normalize_ken_burns(&shot.ken_burns)?;
        shot.transition = normalize_transition(&shot.transition)?;
        shot.html_template_id =
            validate_optional_template_id(shot.html_template_id.take(), "htmlTemplateId")?;

        let job_opt = shot
            .gallery_job_id
            .take()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let asset_opt = shot
            .gallery_asset_id
            .take()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        match (job_opt, asset_opt) {
            (Some(job_id), Some(asset_id)) => {
                Uuid::parse_str(&job_id).map_err(|_| {
                    StoryboardServiceError::InvalidRequest("galleryJobId 必须为合法 UUID".into())
                })?;
                Uuid::parse_str(&asset_id).map_err(|_| {
                    StoryboardServiceError::InvalidRequest("galleryAssetId 必须为合法 UUID".into())
                })?;
                shot.gallery_job_id = Some(job_id);
                shot.gallery_asset_id = Some(asset_id);
            }
            (None, None) => {
                shot.gallery_job_id = None;
                shot.gallery_asset_id = None;
            }
            _ => {
                return Err(StoryboardServiceError::InvalidRequest(
                    "galleryJobId 与 galleryAssetId 必须成对提供".into(),
                ));
            }
        }

        shot.status = match shot.status.trim() {
            "assembled" => "assembled".to_owned(),
            "asset_ready" => "asset_ready".to_owned(),
            "planned" => {
                if shot.gallery_asset_id.is_some() {
                    "asset_ready".to_owned()
                } else {
                    "planned".to_owned()
                }
            }
            _ => {
                if shot.gallery_asset_id.is_some() {
                    "asset_ready".to_owned()
                } else {
                    "planned".to_owned()
                }
            }
        };
    }

    Ok(shots)
}

fn is_attachable_image_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/webp")
}

fn is_attachable_video_mime(mime: &str) -> bool {
    matches!(
        mime,
        "video/mp4" | "video/webm" | "video/quicktime" | "video/x-matroska" | "video/x-msvideo"
    )
}

fn safe_clip_stem(index: usize, shot_id: &str) -> String {
    let short: String = shot_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if short.is_empty() {
        format!("shot-{:02}", index + 1)
    } else {
        format!("shot-{:02}-{short}", index + 1)
    }
}

fn safe_wav_filename(midi_project_id: &str) -> String {
    let short: String = midi_project_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    if short.is_empty() {
        "storyboard-bgm.wav".to_owned()
    } else {
        format!("storyboard-bgm-{short}.wav")
    }
}

/// 剧本分镜持久化与一键装配导演引擎。
pub struct StoryboardService {
    data_dir: PathBuf,
    db: Mutex<Connection>,
}

impl StoryboardService {
    /// 打开或初始化 `data_dir/storyboard/storyboard.sqlite3`（WAL 模式）。
    pub fn open_at(data_dir: PathBuf) -> Result<Self, StoryboardServiceError> {
        let storyboard_dir = data_dir.join("storyboard");
        fs::create_dir_all(&storyboard_dir)?;
        let db_path = storyboard_dir.join("storyboard.sqlite3");
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            r#"PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS storyboard_projects (
               id TEXT PRIMARY KEY NOT NULL,
               title TEXT NOT NULL,
               project_json TEXT NOT NULL,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
            "#,
        )?;
        Ok(Self {
            data_dir,
            db: Mutex::new(conn),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, StoryboardServiceError> {
        self.db.lock().map_err(|_| StoryboardServiceError::Lock)
    }

    /// 列出全部分镜工程（按更新时间倒序）。
    pub fn list_projects(&self) -> Result<Vec<StoryboardProject>, StoryboardServiceError> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT project_json FROM storyboard_projects ORDER BY updated_at DESC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let encoded_rows = rows.collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        drop(db);

        let mut projects = Vec::with_capacity(encoded_rows.len());
        for encoded in encoded_rows {
            let project: StoryboardProject = serde_json::from_str(&encoded)?;
            projects.push(project);
        }
        Ok(projects)
    }

    /// 获取单个分镜工程详情。
    pub fn get_project(&self, id: &str) -> Result<StoryboardProject, StoryboardServiceError> {
        let db = self.db()?;
        load_project_from_db(&db, id)
    }

    /// 从剧本一键拆镜并持久化为新的分镜工程。
    pub fn create_from_script(
        &self,
        req: StoryboardCreateRequest,
    ) -> Result<StoryboardProject, StoryboardServiceError> {
        let title = validate_title(&req.title)?;
        let script = validate_script(&req.script)?;
        let style_preset = match req.style_preset.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => {
                if value.len() > 80 || value.chars().any(char::is_control) {
                    return Err(StoryboardServiceError::InvalidRequest(
                        "stylePreset 不合法".into(),
                    ));
                }
                value.to_owned()
            }
            _ => DEFAULT_STYLE_PRESET.to_owned(),
        };
        let (width, height, fps) = validate_canvas(
            req.width.unwrap_or(DEFAULT_WIDTH),
            req.height.unwrap_or(DEFAULT_HEIGHT),
            req.fps.unwrap_or(DEFAULT_FPS),
        )?;
        let bgm_template_id =
            validate_optional_template_id(req.bgm_template_id, "bgmTemplateId")?;
        let target_shots = match req.target_shots {
            Some(n) if n > MAX_TARGET_SHOTS => {
                return Err(StoryboardServiceError::InvalidRequest(format!(
                    "targetShots 不能超过 {MAX_TARGET_SHOTS}"
                )));
            }
            Some(n) => n,
            None => 0,
        };

        let shots = plan_shots_from_script(&title, &script, &style_preset, target_shots);
        let total_duration_ms = compute_total_duration_ms(&shots);
        let now = Utc::now().to_rfc3339();
        let project = StoryboardProject {
            id: Uuid::new_v4().to_string(),
            title,
            script,
            style_preset,
            width,
            height,
            fps,
            bgm_template_id,
            shots,
            linked_video_project_id: None,
            linked_midi_project_id: None,
            total_duration_ms,
            created_at: now.clone(),
            updated_at: now,
        };

        let encoded = serde_json::to_string(&project)?;
        let db = self.db()?;
        db.execute(
            "INSERT INTO storyboard_projects(id, title, project_json, created_at, updated_at) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                project.id,
                project.title,
                encoded,
                project.created_at,
                project.updated_at
            ],
        )?;
        Ok(project)
    }

    /// 更新分镜工程元信息或分镜列表并落库。
    pub fn update_project(
        &self,
        id: &str,
        req: StoryboardUpdateRequest,
    ) -> Result<StoryboardProject, StoryboardServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;

        if let Some(title) = req.title {
            project.title = validate_title(&title)?;
        }
        if let Some(script) = req.script {
            project.script = validate_script(&script)?;
        }
        if let Some(style_preset) = req.style_preset {
            let trimmed = style_preset.trim();
            if trimmed.is_empty() || trimmed.len() > 80 || trimmed.chars().any(char::is_control) {
                return Err(StoryboardServiceError::InvalidRequest(
                    "stylePreset 不合法".into(),
                ));
            }
            project.style_preset = trimmed.to_owned();
        }
        if let Some(bgm_raw) = req.bgm_template_id {
            project.bgm_template_id =
                validate_optional_template_id(Some(bgm_raw), "bgmTemplateId")?;
        }
        if let Some(shots) = req.shots {
            project.shots = validate_and_normalize_shots(shots)?;
        }

        project.total_duration_ms = compute_total_duration_ms(&project.shots);
        project.updated_at = Utc::now().to_rfc3339();
        persist_project_to_db(&db, &project)?;
        Ok(project)
    }

    /// 将指定图库作品（`job_id` + `asset_id`）绑定到某一分镜并将该镜状态标记为 `asset_ready`。
    pub fn bind_shot_asset(
        &self,
        project_id: &str,
        shot_id: &str,
        job_id: String,
        asset_id: String,
    ) -> Result<StoryboardProject, StoryboardServiceError> {
        let job_id_trimmed = job_id.trim();
        let asset_id_trimmed = asset_id.trim();
        Uuid::parse_str(job_id_trimmed).map_err(|_| {
            StoryboardServiceError::InvalidRequest("jobId 必须为合法 UUID".into())
        })?;
        Uuid::parse_str(asset_id_trimmed).map_err(|_| {
            StoryboardServiceError::InvalidRequest("assetId 必须为合法 UUID".into())
        })?;

        let db = self.db()?;
        let mut project = load_project_from_db(&db, project_id)?;
        let shot = project
            .shots
            .iter_mut()
            .find(|item| item.id == shot_id)
            .ok_or_else(|| {
                StoryboardServiceError::NotFound(format!("分镜工程中未找到分镜: {shot_id}"))
            })?;

        shot.gallery_job_id = Some(job_id_trimmed.to_owned());
        shot.gallery_asset_id = Some(asset_id_trimmed.to_owned());
        shot.status = "asset_ready".to_owned();
        project.updated_at = Utc::now().to_rfc3339();
        persist_project_to_db(&db, &project)?;
        Ok(project)
    }

    /// 删除分镜工程，返回是否确实删除了记录。
    pub fn delete_project(&self, id: &str) -> Result<bool, StoryboardServiceError> {
        let db = self.db()?;
        let changed = db.execute("DELETE FROM storyboard_projects WHERE id = ?1", [id])?;
        Ok(changed > 0)
    }

    /// 一键装配成片：
    /// 1. 按分镜画幅与 fps 创建新视频工程；
    /// 2. 将所有已绑定图库资产的分镜（未绑定者自动从 `core.gallery_recent` 取最近可用作品，空库则跳过）
    ///    挂入 V1 轨道并套用每镜 Ken Burns 运镜、导演风格滤镜与转场；
    /// 3. 按时间线精准排布 T1 花字字幕条；
    /// 4. 若配置了 `bgm_template_id`，自动用 `midi_service` 生成原创配乐 WAV 并注入视频 A1 音轨；
    /// 5. 回写 `linked_video_project_id` / `linked_midi_project_id` 并落库返回装配结果。
    pub fn assemble_to_video(
        &self,
        project_id: &str,
        core: &StudioCore,
        video: &VideoService,
        midi: &MidiService,
    ) -> Result<StoryboardAssembleResult, StoryboardServiceError> {
        let mut storyboard = self.get_project(project_id)?;
        let style = resolve_style_profile(&storyboard.style_preset);

        // 1. 创建目标视频工程并设定画幅与帧率
        let video_name = truncate_chars(
            &format!("{} · 分镜成片", clean_inline_text(&storyboard.title)),
            180,
        );
        let video_project = video.create_project(&video_name)?;
        let video_project_id = video_project.id.clone();

        video.edit_project(
            &video_project_id,
            VideoEdit::SetCanvasSpec {
                spec: VideoCanvasSpec {
                    width: storyboard.width,
                    height: storyboard.height,
                    fps: storyboard.fps,
                },
            },
        )?;

        // 2. 准备图库最近作品兜底池（仅挑选可安全挂载的本地图片/视频，优先图片）
        let fallback_pool = collect_fallback_gallery_assets(core, video)?;
        let mut fallback_cursor = 0usize;

        // 3. 逐镜装配 V1 片段 + 运镜 + 导演滤镜 + 转场
        let mut assembled_clips = 0usize;
        let mut assembled_shot_indices: Vec<usize> = Vec::new();

        for shot_idx in 0..storyboard.shots.len() {
            let shot = &storyboard.shots[shot_idx];
            let explicit_asset = resolve_bound_asset(shot, core, video)?;
            let selected_asset = match explicit_asset {
                Some(found) => Some((found, true)),
                None if !fallback_pool.is_empty() => {
                    let picked = fallback_pool[fallback_cursor % fallback_pool.len()].clone();
                    fallback_cursor += 1;
                    Some((picked, false))
                }
                None => None,
            };

            let Some(((asset_path, media_type), is_explicit)) = selected_asset else {
                continue;
            };

            let clip_name = safe_clip_stem(shot.index, &shot.id);
            let duration_ms = shot
                .duration_ms
                .clamp(MIN_SHOT_DURATION_MS, MAX_SHOT_DURATION_MS);
            let ken_burns = parse_ken_burns_motion(&shot.ken_burns);

            let attached_clip_id = if is_attachable_image_mime(&media_type) {
                let media = video.register_image_asset(&asset_path, &clip_name)?;
                let updated = video.attach_image_clip(
                    &video_project_id,
                    &media.media_id,
                    duration_ms,
                    ken_burns,
                )?;
                updated.clips.last().map(|c| c.id.clone())
            } else if is_attachable_video_mime(&media_type) {
                match video.register_external_video_file(&asset_path, &clip_name) {
                    Ok(media) => {
                        let updated = video.add_clip(&video_project_id, &media.media_id)?;
                        updated.clips.last().map(|c| c.id.clone())
                    }
                    Err(VideoServiceError::ToolUnavailable) if !is_explicit => None,
                    Err(err) => return Err(err.into()),
                }
            } else {
                None
            };

            let Some(clip_id) = attached_clip_id else {
                continue;
            };

            if !style.effects.is_identity() {
                video.edit_project(
                    &video_project_id,
                    VideoEdit::SetEffects {
                        clip_id: clip_id.clone(),
                        effects: style.effects.clone(),
                    },
                )?;
            }

            if assembled_clips > 0 {
                if let Some(transition) = parse_video_transition(&shot.transition) {
                    video.edit_project(
                        &video_project_id,
                        VideoEdit::SetTransition {
                            clip_id,
                            transition: Some(transition),
                        },
                    )?;
                }
            }

            storyboard.shots[shot_idx].status = "assembled".to_owned();
            assembled_shot_indices.push(shot_idx);
            assembled_clips += 1;
        }

        // 4. 精确排布 T1 花字字幕条
        let mut assembled_overlays = 0usize;
        let timeline_total_ms = if assembled_clips > 0 {
            let current_vp = video.get_project(&video_project_id)?;
            let layout = compute_timeline_layout(&current_vp.clips, current_vp.canvas.fps);

            for (shot_idx, slot) in assembled_shot_indices.iter().zip(layout.clips.iter()) {
                let shot = &storyboard.shots[*shot_idx];
                if let Some(overlay) = build_shot_overlay(shot, slot.start_ms, slot.end_ms, &style) {
                    video.edit_project(&video_project_id, VideoEdit::AddOverlay { overlay })?;
                    assembled_overlays += 1;
                }
            }
            layout.total_ms
        } else {
            // 图库为空且无绑定素材时，仍按分镜时长排布 T1 旁白字幕轨，方便后续拖入画面即成片
            let mut cursor_ms = 0u64;
            for shot in &storyboard.shots {
                let end_ms = cursor_ms.saturating_add(shot.duration_ms);
                if let Some(overlay) = build_shot_overlay(shot, cursor_ms, end_ms, &style) {
                    video.edit_project(&video_project_id, VideoEdit::AddOverlay { overlay })?;
                    assembled_overlays += 1;
                }
                cursor_ms = end_ms;
            }
            cursor_ms
        };

        // 5. 若配置了 bgm_template_id，用 MidiService 生成原创配乐 WAV 并注入视频 A1 音轨
        let mut midi_project_id: Option<String> = None;
        let mut bgm_attached = false;
        let mut beat_markers_ms: Vec<u64> = Vec::new();

        if let Some(template_id) = storyboard
            .bgm_template_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            let midi_name = truncate_chars(
                &format!("{} · 原创配乐", clean_inline_text(&storyboard.title)),
                MAX_TITLE_CHARS,
            );
            let midi_project = midi.create_project(MidiProjectCreateRequest {
                name: midi_name,
                bpm: None,
                template_id: Some(template_id),
            })?;
            let rendered = midi.render_wav(&midi_project.id)?;
            let wav_filename = safe_wav_filename(&midi_project.id);

            // 有 ffprobe 时走完整音频探测落盘，离线无 ffprobe 环境自动平滑退回 import_media 落盘 WAV
            let audio_media = match video.import_audio_file(&wav_filename, &rendered.wav_bytes) {
                Ok(record) => record,
                Err(VideoServiceError::ToolUnavailable) => video.import_media(
                    &wav_filename,
                    Cursor::new(rendered.wav_bytes.as_slice()),
                )?,
                Err(err) => return Err(err.into()),
            };

            let source_duration_ms = audio_media
                .duration_ms
                .unwrap_or(rendered.duration_ms)
                .max(1);
            let out_ms = if timeline_total_ms > 0 {
                timeline_total_ms.min(source_duration_ms).max(1)
            } else {
                source_duration_ms
            };
            let fade_in_ms = 400u64.min(out_ms / 4);
            let fade_out_ms = 800u64.min(out_ms / 3);

            let audio_clip = VideoAudioClip {
                id: Uuid::new_v4().to_string(),
                media_id: audio_media.media_id,
                name: truncate_chars(&clean_inline_text(&midi_project.name), 180),
                source_duration_ms,
                start_ms: 0,
                in_ms: 0,
                out_ms,
                volume: 0.78,
                fade_in_ms,
                fade_out_ms,
            };
            video.edit_project(&video_project_id, VideoEdit::AddAudio { audio: audio_clip })?;

            midi_project_id = Some(midi_project.id);
            bgm_attached = true;
            beat_markers_ms = rendered.beat_markers_ms;
        }

        // 6. 回写关联工程 ID 并持久化
        storyboard.linked_video_project_id = Some(video_project_id.clone());
        storyboard.linked_midi_project_id = midi_project_id.clone();
        storyboard.total_duration_ms = compute_total_duration_ms(&storyboard.shots);
        storyboard.updated_at = Utc::now().to_rfc3339();
        {
            let db = self.db()?;
            persist_project_to_db(&db, &storyboard)?;
        }

        Ok(StoryboardAssembleResult {
            storyboard,
            video_project_id,
            midi_project_id,
            assembled_clips,
            assembled_overlays,
            bgm_attached,
            beat_markers_ms,
        })
    }
}

fn resolve_bound_asset(
    shot: &StoryboardShot,
    core: &StudioCore,
    video: &VideoService,
) -> Result<Option<(PathBuf, String)>, StoryboardServiceError> {
    let (Some(job_str), Some(asset_str)) = (
        shot.gallery_job_id.as_deref(),
        shot.gallery_asset_id.as_deref(),
    ) else {
        return Ok(None);
    };
    let (Ok(job_id), Ok(asset_id)) = (Uuid::parse_str(job_str), Uuid::parse_str(asset_str)) else {
        return Ok(None);
    };

    if let Some((path, media_type)) = core
        .image_asset_path(job_id, asset_id)
        .map_err(|err| StoryboardServiceError::Gallery(err.to_string()))?
    {
        if path.is_file()
            && (is_attachable_image_mime(&media_type) || is_attachable_video_mime(&media_type))
        {
            return Ok(Some((path, media_type)));
        }
    }

    if let Some((path, media_type)) = video.video_asset_path(asset_id)? {
        if path.is_file() && is_attachable_video_mime(&media_type) {
            return Ok(Some((path, media_type)));
        }
    }

    Ok(None)
}

fn collect_fallback_gallery_assets(
    core: &StudioCore,
    video: &VideoService,
) -> Result<Vec<(PathBuf, String)>, StoryboardServiceError> {
    let recent = core
        .gallery_recent(32, Some(video))
        .map_err(|err| StoryboardServiceError::Gallery(err.to_string()))?;

    let mut images = Vec::new();
    let mut videos = Vec::new();

    for item in recent.items {
        if is_attachable_image_mime(&item.media_type) {
            if let Some((path, media_type)) = core
                .image_asset_path(item.job_id, item.asset_id)
                .map_err(|err| StoryboardServiceError::Gallery(err.to_string()))?
            {
                if path.is_file() {
                    images.push((path, media_type));
                }
            }
        } else if is_attachable_video_mime(&item.media_type) {
            if let Some((path, media_type)) = core
                .image_asset_path(item.job_id, item.asset_id)
                .map_err(|err| StoryboardServiceError::Gallery(err.to_string()))?
            {
                if path.is_file() {
                    videos.push((path, media_type));
                    continue;
                }
            }
            if let Some((path, media_type)) = video.video_asset_path(item.asset_id)? {
                if path.is_file() {
                    videos.push((path, media_type));
                }
            }
        }
    }

    // 优先使用图片资产（离线无 ffprobe 亦可 100% 挂载并带 Ken Burns 运镜），其次追加视频资产
    images.extend(videos);
    Ok(images)
}

fn build_shot_overlay(
    shot: &StoryboardShot,
    slot_start_ms: u64,
    slot_end_ms: u64,
    style: &StyleProfile,
) -> Option<VideoTextOverlay> {
    let text = truncate_chars(&clean_inline_text(&shot.narration), 480);
    if text.is_empty() {
        return None;
    }

    let safe_end = slot_end_ms.max(slot_start_ms.saturating_add(200));
    let (start_ms, end_ms) = if safe_end.saturating_sub(slot_start_ms) > 360 {
        (slot_start_ms.saturating_add(120), safe_end.saturating_sub(120))
    } else {
        (slot_start_ms, safe_end)
    };

    let (overlay_style, font_size, y_ratio) = match shot.kind {
        StoryboardShotKind::HtmlTitle => ("title", 54u32, 0.50f32),
        StoryboardShotKind::HtmlOutro => ("title", 46u32, 0.56f32),
        StoryboardShotKind::ImageKenBurns | StoryboardShotKind::AiVideo => (
            style.subtitle_style,
            style.subtitle_font_size,
            style.subtitle_y_ratio,
        ),
    };

    Some(VideoTextOverlay {
        id: Uuid::new_v4().to_string(),
        text,
        start_ms,
        end_ms,
        x_ratio: 0.5,
        y_ratio,
        font_size,
        color: style.subtitle_color.to_owned(),
        bg_color: style.subtitle_bg.map(str::to_owned),
        style: overlay_style.to_owned(),
    })
}

fn load_project_from_db(
    db: &Connection,
    id: &str,
) -> Result<StoryboardProject, StoryboardServiceError> {
    let encoded = db
        .query_row(
            "SELECT project_json FROM storyboard_projects WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(encoded) = encoded else {
        return Err(StoryboardServiceError::NotFound(format!(
            "未找到分镜工程: {id}"
        )));
    };
    Ok(serde_json::from_str(&encoded)?)
}

fn persist_project_to_db(
    db: &Connection,
    project: &StoryboardProject,
) -> Result<(), StoryboardServiceError> {
    let encoded = serde_json::to_string(project)?;
    let changed = db.execute(
        "UPDATE storyboard_projects SET title = ?2, project_json = ?3, updated_at = ?4 WHERE id = ?1",
        params![project.id, project.title, encoded, project.updated_at],
    )?;
    if changed == 0 {
        return Err(StoryboardServiceError::NotFound(format!(
            "未找到分镜工程: {}",
            project.id
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video_service::VideoConfig;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "studio-storyboard-test-{label}-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_test_png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(64, 64, image::Rgba([r, g, b, 255]));
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode test png");
        cursor.into_inner()
    }

    #[test]
    fn plan_shots_splits_script_with_clamped_durations_and_alternating_motion() {
        let script = "夜幕降临，城市霓虹在雨水中缓缓亮起。\
            少女推开天台木门，微风吹起衣角与星光。\
            远处的电车在月光下奔跑穿行，拉出一道银蓝轨迹。\
            这是一个特别长特别长特别长特别长特别长特别长特别长特别长特别长的旁白段落，用来验证按每秒约四点五个字的语速计算会被稳妥钳位到上限以内。\
            Moonlight settles over the skyline as dawn quietly returns.";

        let shots = plan_shots_from_script("月夜漫游", script, "moonlight_cinema", 5);
        assert_eq!(shots.len(), 5);
        assert_eq!(shots[0].kind, StoryboardShotKind::HtmlTitle);
        assert_eq!(shots[0].transition, "none");
        assert_eq!(shots[0].html_template_id.as_deref(), Some("moonlight-intro"));
        assert_eq!(shots[4].kind, StoryboardShotKind::HtmlOutro);
        assert_eq!(shots[4].html_template_id.as_deref(), Some("moonlight-credits"));
        assert_eq!(shots[4].transition, "fade");

        for (idx, shot) in shots.iter().enumerate() {
            assert_eq!(shot.index, idx);
            assert_eq!(shot.status, "planned");
            assert!(
                (PLANNED_MIN_DURATION_MS..=PLANNED_MAX_DURATION_MS).contains(&shot.duration_ms),
                "shot {idx} duration out of range: {}",
                shot.duration_ms
            );
            assert!(
                shot.visual_prompt.contains("月光电影"),
                "shot {idx} missing style cue: {}",
                shot.visual_prompt
            );
            assert!(matches!(
                shot.ken_burns.as_str(),
                "zoom-in" | "zoom-out" | "pan-left" | "pan-right" | "none"
            ));
            assert!(matches!(
                shot.transition.as_str(),
                "fade" | "dissolve" | "smoothleft" | "wipeleft" | "none"
            ));
            if idx > 0 {
                assert_ne!(
                    shot.ken_burns,
                    shots[idx - 1].ken_burns,
                    "adjacent shots must alternate Ken Burns motion"
                );
                assert_ne!(shot.transition, "none");
            }
        }

        // 超长句应触顶 6500ms
        assert!(shots.iter().any(|shot| shot.duration_ms == PLANNED_MAX_DURATION_MS));
        // 含动态词“奔跑”的中段分镜应自动识别为 AiVideo
        assert!(shots.iter().any(|shot| shot.kind == StoryboardShotKind::AiVideo));
    }

    #[test]
    fn plan_shots_handles_empty_short_and_explicit_target_counts() {
        let single = plan_shots_from_script("独白", "短句测试。", "cyber_pulse", 1);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].kind, StoryboardShotKind::ImageKenBurns);
        assert_eq!(single[0].duration_ms, PLANNED_MIN_DURATION_MS);
        assert!(single[0].visual_prompt.contains("赛博霓虹"));

        let pair = plan_shots_from_script("双镜", "开场白。落幕辞。", "film_orange", 2);
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].kind, StoryboardShotKind::HtmlTitle);
        assert_eq!(pair[1].kind, StoryboardShotKind::HtmlOutro);

        let fallback = plan_shots_from_script("空白灵感", "   ", "vintage_film", 4);
        assert_eq!(fallback.len(), 4);
        assert!(fallback.iter().all(|shot| !shot.narration.is_empty()));
        assert!(fallback.iter().all(|shot| shot.visual_prompt.contains("复古")));
    }

    #[test]
    fn storyboard_service_crud_bind_asset_and_restart_persistence() {
        let dir = temp_dir("crud");
        let svc = StoryboardService::open_at(dir.clone()).expect("open storyboard service");
        assert!(svc.list_projects().expect("list empty").is_empty());

        let created = svc
            .create_from_script(StoryboardCreateRequest {
                title: "星夜纪行".into(),
                script: "第一幕在林间亮起灯火。第二幕微风拂过湖面。第三幕群星落入镜湖。".into(),
                style_preset: Some("moonlight_cinema".into()),
                width: Some(1080),
                height: Some(1920),
                fps: Some(24),
                bgm_template_id: Some("moonlight_nocturne".into()),
                target_shots: Some(4),
            })
            .expect("create storyboard");

        assert_eq!(created.shots.len(), 4);
        assert_eq!(created.width, 1080);
        assert_eq!(created.height, 1920);
        assert_eq!(created.fps, 24);
        assert_eq!(
            created.total_duration_ms,
            created.shots.iter().map(|s| s.duration_ms).sum::<u64>()
        );

        // 绑定合法图库资产
        let shot_id = created.shots[1].id.clone();
        let job_id = Uuid::new_v4().to_string();
        let asset_id = Uuid::new_v4().to_string();
        let bound = svc
            .bind_shot_asset(&created.id, &shot_id, job_id.clone(), asset_id.clone())
            .expect("bind asset");
        assert_eq!(bound.shots[1].gallery_job_id.as_deref(), Some(job_id.as_str()));
        assert_eq!(
            bound.shots[1].gallery_asset_id.as_deref(),
            Some(asset_id.as_str())
        );
        assert_eq!(bound.shots[1].status, "asset_ready");

        // 非法 UUID 必须被拒绝
        assert!(
            svc.bind_shot_asset(&created.id, &shot_id, "not-a-uuid".into(), asset_id)
                .is_err()
        );

        // 更新标题与单镜时长并重算总时长
        let mut edited_shots = bound.shots.clone();
        edited_shots[0].duration_ms = 5000;
        let updated = svc
            .update_project(
                &created.id,
                StoryboardUpdateRequest {
                    title: Some("星夜纪行 · 导演剪辑版".into()),
                    script: None,
                    style_preset: Some("cyber_pulse".into()),
                    bgm_template_id: Some("cyber_pulse".into()),
                    shots: Some(edited_shots),
                },
            )
            .expect("update storyboard");
        assert_eq!(updated.title, "星夜纪行 · 导演剪辑版");
        assert_eq!(updated.style_preset, "cyber_pulse");
        assert_eq!(updated.bgm_template_id.as_deref(), Some("cyber_pulse"));
        assert_eq!(updated.shots[0].duration_ms, 5000);
        assert_eq!(
            updated.total_duration_ms,
            updated.shots.iter().map(|s| s.duration_ms).sum::<u64>()
        );

        // 模拟重启：重新打开 SQLite 验证完整持久化
        drop(svc);
        let reopened = StoryboardService::open_at(dir.clone()).expect("reopen storyboard");
        let loaded = reopened.get_project(&created.id).expect("reload project");
        assert_eq!(loaded, updated);
        assert_eq!(reopened.list_projects().expect("list").len(), 1);

        // 删除后不可再查
        assert!(reopened.delete_project(&created.id).expect("delete"));
        assert!(!reopened.delete_project(&created.id).expect("delete twice"));
        assert!(reopened.get_project(&created.id).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn storyboard_models_serialize_to_expected_json_contract() {
        let shots = plan_shots_from_script("契约校验", "开场。核心画面。尾声。", "moonlight_cinema", 3);
        let shot_json = serde_json::to_value(&shots[0]).expect("serialize shot");
        assert_eq!(shot_json["kind"], "html_title");
        assert!(shot_json.get("visualPrompt").is_some());
        assert!(shot_json.get("durationMs").is_some());
        assert!(shot_json.get("kenBurns").is_some());
        assert!(shot_json.get("htmlTemplateId").is_some());
        assert!(shot_json.get("visual_prompt").is_none());

        let req_json = serde_json::json!({
            "title": "极光列车",
            "script": "列车驶入极夜。",
            "stylePreset": "film_orange",
            "bgmTemplateId": "dawn_overture",
            "targetShots": 4
        });
        let parsed: StoryboardCreateRequest =
            serde_json::from_value(req_json).expect("deserialize create request");
        assert_eq!(parsed.title, "极光列车");
        assert_eq!(parsed.style_preset.as_deref(), Some("film_orange"));
        assert_eq!(parsed.bgm_template_id.as_deref(), Some("dawn_overture"));
        assert_eq!(parsed.target_shots, Some(4));
    }

    #[test]
    fn assemble_to_video_connects_gallery_clips_subtitles_and_midi_bgm() {
        let dir = temp_dir("assemble");
        let core = StudioCore::open_at_with_test_tokens(&dir, "test-api-tok", "test-admin-tok")
            .expect("open core");
        let video = VideoService::open_at(&dir, VideoConfig::default()).expect("open video");
        let midi = MidiService::open_at(dir.clone()).expect("open midi");
        let storyboard = StoryboardService::open_at(dir.clone()).expect("open storyboard");

        // 写入 2 张真实 PNG 作品到图库
        let (job1, _) = core
            .import_comfy_image(Uuid::new_v4(), "sb-frame-1", &make_test_png(30, 50, 120))
            .expect("import gallery image 1");
        let (job2, _) = core
            .import_comfy_image(Uuid::new_v4(), "sb-frame-2", &make_test_png(140, 80, 190))
            .expect("import gallery image 2");

        let proj = storyboard
            .create_from_script(StoryboardCreateRequest {
                title: "银月序章".into(),
                script: "银色月光照亮静谧长街。玻璃窗内浮起微光。风穿过屋檐，带走今夜回响。".into(),
                style_preset: Some("moonlight_cinema".into()),
                width: Some(1280),
                height: Some(720),
                fps: Some(30),
                bgm_template_id: Some("moonlight_nocturne".into()),
                target_shots: Some(4),
            })
            .expect("create storyboard");

        // 显式绑定第 0 镜与第 1 镜，其余分镜验证 gallery_recent 自动补齐
        let _ = storyboard
            .bind_shot_asset(
                &proj.id,
                &proj.shots[0].id,
                job1.job_id.to_string(),
                job1.artifacts[0].asset_id.clone(),
            )
            .expect("bind shot 0");
        let _ = storyboard
            .bind_shot_asset(
                &proj.id,
                &proj.shots[1].id,
                job2.job_id.to_string(),
                job2.artifacts[0].asset_id.clone(),
            )
            .expect("bind shot 1");

        let result = storyboard
            .assemble_to_video(&proj.id, &core, &video, &midi)
            .expect("assemble to video");

        assert_eq!(result.assembled_clips, 4);
        assert_eq!(result.assembled_overlays, 4);
        assert!(result.bgm_attached);
        let midi_id = result
            .midi_project_id
            .clone()
            .expect("linked midi project id");
        assert!(!result.beat_markers_ms.is_empty());
        assert_eq!(
            result.storyboard.linked_video_project_id.as_deref(),
            Some(result.video_project_id.as_str())
        );
        assert_eq!(
            result.storyboard.linked_midi_project_id.as_deref(),
            Some(midi_id.as_str())
        );
        assert!(
            result
                .storyboard
                .shots
                .iter()
                .all(|shot| shot.status == "assembled")
        );

        // 核实视频工程里真实落地了画幅、4 条片段、滤镜、转场、4 条字幕与 1 条原创 MIDI WAV 音轨
        let vp = video
            .get_project(&result.video_project_id)
            .expect("load assembled video project");
        assert_eq!(vp.canvas.width, 1280);
        assert_eq!(vp.canvas.height, 720);
        assert_eq!(vp.canvas.fps, 30);
        assert_eq!(vp.clips.len(), 4);
        assert_eq!(vp.overlays.len(), 4);
        assert_eq!(vp.audio_clips.len(), 1);
        assert_eq!(vp.clips[0].effects.preset, VideoFilterPreset::Moonlight);
        assert_eq!(vp.clips[0].transition_in, None);
        assert!(vp.clips[1].transition_in.is_some());
        assert_eq!(vp.clips[0].ken_burns, KenBurnsMotion::ZoomIn);
        assert_eq!(vp.clips[1].ken_burns, KenBurnsMotion::PanRight);

        // 核实 MIDI 工程与音频媒体均真实可查
        let mp = midi.get_project(&midi_id).expect("load linked midi project");
        assert!(!mp.tracks.is_empty());
        let audio_media_id = Uuid::parse_str(&vp.audio_clips[0].media_id).expect("audio uuid");
        let (wav_path, wav_mime) = video
            .video_asset_path(audio_media_id)
            .expect("query wav asset")
            .expect("wav asset exists");
        assert_eq!(wav_mime, "audio/wav");
        assert!(wav_path.is_file());

        // 核实分镜关联字段已持久化
        let reloaded = storyboard.get_project(&proj.id).expect("reload storyboard");
        assert_eq!(
            reloaded.linked_video_project_id.as_deref(),
            Some(result.video_project_id.as_str())
        );
        assert_eq!(
            reloaded.linked_midi_project_id.as_deref(),
            Some(midi_id.as_str())
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn assemble_to_video_handles_empty_gallery_and_no_bgm_gracefully() {
        let dir = temp_dir("empty-gallery");
        let core = StudioCore::open_at_with_test_tokens(&dir, "test-api-tok", "test-admin-tok")
            .expect("open core");
        let video = VideoService::open_at(&dir, VideoConfig::default()).expect("open video");
        let midi = MidiService::open_at(dir.clone()).expect("open midi");
        let storyboard = StoryboardService::open_at(dir.clone()).expect("open storyboard");

        let proj = storyboard
            .create_from_script(StoryboardCreateRequest {
                title: "静默草图".into(),
                script: "第一句旁白。第二句旁白。第三句收尾。".into(),
                style_preset: Some("film_orange".into()),
                width: Some(1920),
                height: Some(1080),
                fps: Some(25),
                bgm_template_id: None,
                target_shots: Some(3),
            })
            .expect("create storyboard");

        let result = storyboard
            .assemble_to_video(&proj.id, &core, &video, &midi)
            .expect("assemble empty gallery");

        assert_eq!(result.assembled_clips, 0);
        assert_eq!(result.assembled_overlays, 3);
        assert!(!result.bgm_attached);
        assert_eq!(result.midi_project_id, None);
        assert!(result.beat_markers_ms.is_empty());

        let vp = video
            .get_project(&result.video_project_id)
            .expect("load video project");
        assert_eq!(vp.canvas.width, 1920);
        assert_eq!(vp.canvas.height, 1080);
        assert_eq!(vp.canvas.fps, 25);
        assert!(vp.clips.is_empty());
        assert_eq!(vp.overlays.len(), 3);
        assert!(vp.audio_clips.is_empty());

        let _ = fs::remove_dir_all(dir);
    }
}
