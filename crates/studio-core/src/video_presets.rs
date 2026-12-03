use serde::{Deserialize, Serialize};
use studio_api::{
    KenBurnsMotion, VideoEffect, VideoFilterPreset, VideoTransition, VideoTransitionKind,
};

/// 导演风格包配套的默认字幕 / 花字外观（可直接填充 `VideoTextOverlay`）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectorTextStyle {
    /// 对应 `VideoTextOverlay.style`："title" | "subtitle" | "badge" | "kinetic"
    pub style: String,
    /// 字幕文字主色（十六进制，例如 "#F4F6FF"）
    pub color: String,
    /// 可选字幕背景色（十六进制，例如 "#0B1028B8"）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<String>,
    /// 推荐字号（12..=200）
    pub font_size: u32,
    /// 推荐归一化纵坐标位置（0.0..=1.0）
    pub y_ratio: f32,
}

/// 一键导演风格包：打包调色、转场、Ken Burns 运镜、默认倍速、字幕风格与推荐开场动画模板，
/// 供桌面端视频工坊与 MCP Agent 一键套用到任意视频工程。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectorPreset {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub accent_color: String,
    pub effects: VideoEffect,
    pub transition: VideoTransition,
    pub ken_burns: KenBurnsMotion,
    /// 默认片段播放倍速（0.25..=4.0）
    pub default_speed: f32,
    pub text_style: DirectorTextStyle,
    /// 推荐搭配的内置 HTML 动画模板 ID（对应 `html_anim_service::builtin_templates`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_template_id: Option<String>,
}

/// 返回 5 套内置一键导演风格包。
pub fn builtin_director_presets() -> Vec<DirectorPreset> {
    vec![
        DirectorPreset {
            id: "moonlight-cinema".into(),
            name: "月影清辉 · 视觉宣传片".into(),
            tagline: "银蓝月光 · 柔光叠化 · 缓慢推镜".into(),
            description: "清冷月影青紫调色搭配 500ms 柔光叠化与缓慢推近运镜，适合角色展示、视觉宣传片与氛围概念短片。".into(),
            accent_color: "#C4B5FD".into(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Moonlight,
                contrast: 1.06,
                saturation: 1.08,
                vignette: 0.22,
                ..VideoEffect::default()
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::Dissolve,
                duration_ms: 500,
            },
            ken_burns: KenBurnsMotion::ZoomIn,
            default_speed: 1.0,
            text_style: DirectorTextStyle {
                style: "subtitle".into(),
                color: "#F4F6FF".into(),
                bg_color: Some("#0B1028B8".into()),
                font_size: 42,
                y_ratio: 0.84,
            },
            recommended_template_id: Some("moonlight-intro".into()),
        },
        DirectorPreset {
            id: "cyber-pulse".into(),
            name: "赛博高燃 · 节奏卡点".into(),
            tagline: "高饱和霓虹 · 推镜快切 · 1.15x 高燃节拍".into(),
            description: "赛博高反差霓虹调色配合 350ms 推镜快切、1.15 倍速节奏与动感大字花字，适合电子音乐混剪与高能卡点片。".into(),
            accent_color: "#7CF7FF".into(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Cyber,
                contrast: 1.14,
                saturation: 1.22,
                vignette: 0.18,
                ..VideoEffect::default()
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::ZoomIn,
                duration_ms: 350,
            },
            ken_burns: KenBurnsMotion::None,
            default_speed: 1.15,
            text_style: DirectorTextStyle {
                style: "kinetic".into(),
                color: "#7CF7FF".into(),
                bg_color: Some("#07081ACC".into()),
                font_size: 56,
                y_ratio: 0.52,
            },
            recommended_template_id: Some("cyber-glitch-title".into()),
        },
        DirectorPreset {
            id: "film-vlog".into(),
            name: "电影胶片 · 温暖旅拍".into(),
            tagline: "青橙电影感 · 黑场呼吸 · 横摇叙事".into(),
            description: "电影青橙色调搭配 450ms 黑场淡化与向右横摇运镜，配温暖奶油金标题，适合旅拍 Vlog 与生活纪实叙事。".into(),
            accent_color: "#FFF2DC".into(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Cinematic,
                contrast: 1.08,
                saturation: 1.04,
                vignette: 0.28,
                ..VideoEffect::default()
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::Fade,
                duration_ms: 450,
            },
            ken_burns: KenBurnsMotion::PanRight,
            default_speed: 1.0,
            text_style: DirectorTextStyle {
                style: "title".into(),
                color: "#FFF2DC".into(),
                bg_color: None,
                font_size: 52,
                y_ratio: 0.80,
            },
            recommended_template_id: Some("split-chapter-card".into()),
        },
        DirectorPreset {
            id: "vintage-archive".into(),
            name: "复古银盐 · 胶片手账".into(),
            tagline: "暖褐怀旧 · 柔和暗角 · 纸质角标".into(),
            description: "低饱和复古胶片质感、浓郁暗角与 450ms 向左擦除翻页转场，搭配手账风暖杏角标，适合回忆录与影像手账。".into(),
            accent_color: "#FFE8C2".into(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Vintage,
                contrast: 1.05,
                saturation: 0.88,
                vignette: 0.35,
                ..VideoEffect::default()
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::WipeLeft,
                duration_ms: 450,
            },
            ken_burns: KenBurnsMotion::None,
            default_speed: 1.0,
            text_style: DirectorTextStyle {
                style: "badge".into(),
                color: "#FFE8C2".into(),
                bg_color: Some("#261B12CC".into()),
                font_size: 36,
                y_ratio: 0.86,
            },
            recommended_template_id: Some("butterfly-lower-third".into()),
        },
        DirectorPreset {
            id: "monochrome-art".into(),
            name: "黑白银盐 · 极简艺术展".into(),
            tagline: "高反差银盐 · 光圈展开 · 缓慢拉远".into(),
            description: "纯净零饱和黑白高反差影调结合 550ms 光圈展开转场与缓慢拉远镜头，呈现美术馆画册级的极简克制美学。".into(),
            accent_color: "#FFFFFF".into(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Bw,
                contrast: 1.18,
                saturation: 0.0,
                vignette: 0.32,
                ..VideoEffect::default()
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::CircleOpen,
                duration_ms: 550,
            },
            ken_burns: KenBurnsMotion::ZoomOut,
            default_speed: 1.0,
            text_style: DirectorTextStyle {
                style: "title".into(),
                color: "#FFFFFF".into(),
                bg_color: None,
                font_size: 54,
                y_ratio: 0.50,
            },
            recommended_template_id: Some("moonlight-credits".into()),
        },
    ]
}

/// 按 ID 查找内置导演风格包（自动忽略首尾空白与大小写差异）。
pub fn find_director_preset(id: &str) -> Option<DirectorPreset> {
    let key = id.trim();
    if key.is_empty() {
        return None;
    }
    builtin_director_presets()
        .into_iter()
        .find(|preset| preset.id.eq_ignore_ascii_case(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn is_valid_hex_color(value: &str) -> bool {
        let Some(hex) = value.strip_prefix('#') else {
            return false;
        };
        (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[test]
    fn builtin_director_presets_have_unique_ids_and_valid_ranges() {
        let presets = builtin_director_presets();
        assert_eq!(presets.len(), 5);

        let expected_ids = [
            "moonlight-cinema",
            "cyber-pulse",
            "film-vlog",
            "vintage-archive",
            "monochrome-art",
        ];
        let mut seen = HashSet::new();

        for (preset, expected_id) in presets.iter().zip(expected_ids) {
            assert_eq!(preset.id, expected_id);
            assert!(seen.insert(preset.id.clone()), "duplicate preset id: {}", preset.id);
            assert!(!preset.name.trim().is_empty());
            assert!(!preset.tagline.trim().is_empty());
            assert!(!preset.description.trim().is_empty());
            assert!(
                is_valid_hex_color(&preset.accent_color),
                "invalid accent color for {}",
                preset.id
            );

            // 调色参数均在 VideoEffect 安全范围内
            let fx = &preset.effects;
            assert!(fx.brightness.is_finite() && (-1.0..=1.0).contains(&fx.brightness));
            assert!(fx.contrast.is_finite() && (0.2..=2.5).contains(&fx.contrast));
            assert!(fx.saturation.is_finite() && (0.0..=3.0).contains(&fx.saturation));
            assert!(fx.blur.is_finite() && (0.0..=12.0).contains(&fx.blur));
            assert!(fx.vignette.is_finite() && (0.0..=1.0).contains(&fx.vignette));
            assert!(fx.sharpen.is_finite() && (0.0..=2.0).contains(&fx.sharpen));
            assert_eq!(fx.clamped(), *fx);

            // 转场时长在 VideoService 合法范围 50..=5000ms 内
            assert_ne!(preset.transition.kind, VideoTransitionKind::None);
            assert!((50..=5000).contains(&preset.transition.duration_ms));

            // 倍速在 VideoClip 合法范围 0.25..=4.0 内
            assert!(
                preset.default_speed.is_finite() && (0.25..=4.0).contains(&preset.default_speed)
            );

            // 字幕样式与颜色合法
            assert!(matches!(
                preset.text_style.style.as_str(),
                "title" | "subtitle" | "badge" | "kinetic"
            ));
            assert!(is_valid_hex_color(&preset.text_style.color));
            if let Some(bg) = &preset.text_style.bg_color {
                assert!(is_valid_hex_color(bg));
            }
            assert!((12..=200).contains(&preset.text_style.font_size));
            assert!(
                preset.text_style.y_ratio.is_finite()
                    && (0.0..=1.0).contains(&preset.text_style.y_ratio)
            );

            // 推荐动画模板 ID 均存在于内置模板库中
            if let Some(tpl_id) = &preset.recommended_template_id {
                assert!(
                    crate::html_anim_service::find_template(tpl_id).is_some(),
                    "recommended template {} for preset {} not found",
                    tpl_id,
                    preset.id
                );
            }
        }
    }

    #[test]
    fn find_director_preset_resolves_exact_and_case_insensitive_ids() {
        let moonlight = find_director_preset("moonlight-cinema").expect("moonlight-cinema missing");
        assert_eq!(moonlight.effects.preset, VideoFilterPreset::Moonlight);
        assert_eq!(moonlight.effects.contrast, 1.06);
        assert_eq!(moonlight.effects.saturation, 1.08);
        assert_eq!(moonlight.effects.vignette, 0.22);
        assert_eq!(moonlight.transition.kind, VideoTransitionKind::Dissolve);
        assert_eq!(moonlight.transition.duration_ms, 500);
        assert_eq!(moonlight.ken_burns, KenBurnsMotion::ZoomIn);
        assert_eq!(moonlight.text_style.style, "subtitle");
        assert_eq!(moonlight.text_style.color, "#F4F6FF");

        let cyber = find_director_preset("  CYBER-PULSE ").expect("cyber-pulse missing");
        assert_eq!(cyber.effects.preset, VideoFilterPreset::Cyber);
        assert_eq!(cyber.default_speed, 1.15);
        assert_eq!(cyber.transition.kind, VideoTransitionKind::ZoomIn);
        assert_eq!(cyber.transition.duration_ms, 350);
        assert_eq!(cyber.text_style.style, "kinetic");
        assert_eq!(cyber.text_style.color, "#7CF7FF");

        let vlog = find_director_preset("film-vlog").expect("film-vlog missing");
        assert_eq!(vlog.effects.preset, VideoFilterPreset::Cinematic);
        assert_eq!(vlog.transition.kind, VideoTransitionKind::Fade);
        assert_eq!(vlog.transition.duration_ms, 450);
        assert_eq!(vlog.ken_burns, KenBurnsMotion::PanRight);
        assert_eq!(vlog.text_style.style, "title");
        assert_eq!(vlog.text_style.color, "#FFF2DC");

        let vintage = find_director_preset("vintage-archive").expect("vintage-archive missing");
        assert_eq!(vintage.effects.preset, VideoFilterPreset::Vintage);
        assert_eq!(vintage.transition.kind, VideoTransitionKind::WipeLeft);
        assert_eq!(vintage.transition.duration_ms, 450);
        assert_eq!(vintage.text_style.style, "badge");
        assert_eq!(vintage.text_style.color, "#FFE8C2");

        let mono = find_director_preset("monochrome-art").expect("monochrome-art missing");
        assert_eq!(mono.effects.preset, VideoFilterPreset::Bw);
        assert_eq!(mono.effects.saturation, 0.0);
        assert_eq!(mono.transition.kind, VideoTransitionKind::CircleOpen);
        assert_eq!(mono.transition.duration_ms, 550);
        assert_eq!(mono.ken_burns, KenBurnsMotion::ZoomOut);
        assert_eq!(mono.text_style.style, "title");
        assert_eq!(mono.text_style.color, "#FFFFFF");

        assert!(find_director_preset("").is_none());
        assert!(find_director_preset("unknown-preset").is_none());
    }

    #[test]
    fn director_preset_serializes_in_camel_case_and_round_trips() {
        for preset in builtin_director_presets() {
            let value = serde_json::to_value(&preset).expect("serialize DirectorPreset");
            let obj = value.as_object().expect("JSON object");
            assert!(obj.contains_key("accentColor"));
            assert!(obj.contains_key("kenBurns"));
            assert!(obj.contains_key("defaultSpeed"));
            assert!(obj.contains_key("textStyle"));
            assert!(obj.contains_key("recommendedTemplateId"));
            assert!(!obj.contains_key("accent_color"));
            assert!(!obj.contains_key("ken_burns"));
            assert!(!obj.contains_key("default_speed"));
            assert!(!obj.contains_key("text_style"));
            assert!(!obj.contains_key("recommended_template_id"));

            let transition = obj["transition"].as_object().expect("transition object");
            assert!(transition.contains_key("durationMs"));
            assert!(!transition.contains_key("duration_ms"));

            let text_style = obj["textStyle"].as_object().expect("textStyle object");
            assert!(text_style.contains_key("fontSize"));
            assert!(text_style.contains_key("yRatio"));
            assert!(!text_style.contains_key("font_size"));
            assert!(!text_style.contains_key("y_ratio"));
            assert!(!text_style.contains_key("bg_color"));

            let round_tripped: DirectorPreset =
                serde_json::from_value(value).expect("deserialize DirectorPreset");
            assert_eq!(round_tripped, preset);
        }
    }
}
