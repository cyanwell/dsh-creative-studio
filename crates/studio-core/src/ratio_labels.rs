//! 比例的中英标签（照 dsh-image-gen 的 src/ratio-labels.ts:1-34）。
//!
//! ★ 为什么要有这张表：画幅比例在界面上必须是人话（「16:9 宽屏」而不是「16:9」），
//!   而比例字符串是**用户/接口传进来的**（可能是表里没有的值）。查不到时必须原样回显 ——
//!   猜一个近似值比不解释更坏：「9:21 超高」被显示成「9:16 竖屏」，用户会按错的画幅去下单。

/// 一行一条，字段是（比例值, 中文标签, 英文标签），顺序照 ratio-labels.ts:2-29 原样抄。
/// 改成表而不是 match：TS 那边就是一张表，两边并排对照时逐条能对上。
const RATIO_LABELS: &[(&str, &str, &str)] = &[
    ("auto", "自动", "Auto"),
    ("1:1", "1:1 方形", "1:1 Square"),
    ("3:2", "3:2 横向", "3:2 Landscape"),
    ("2:3", "2:3 肖像", "2:3 Portrait"),
    ("4:3", "4:3 横向", "4:3 Landscape"),
    ("3:4", "3:4 竖向", "3:4 Portrait"),
    ("4:5", "4:5 肖像", "4:5 Portrait"),
    ("5:4", "5:4 横向", "5:4 Landscape"),
    ("16:9", "16:9 宽屏", "16:9 Widescreen"),
    ("9:16", "9:16 竖屏", "9:16 Portrait"),
    ("21:9", "21:9 超宽", "21:9 Ultrawide"),
    ("2:1", "2:1 全景", "2:1 Panorama"),
    ("1:2", "1:2 竖向", "1:2 Portrait"),
    ("3:1", "3:1 全景", "3:1 Panorama"),
    ("1:3", "1:3 长条", "1:3 Tall"),
    ("9:21", "9:21 超高", "9:21 Tall"),
    ("7:5", "7:5 横向", "7:5 Landscape"),
    ("5:7", "5:7 肖像", "5:7 Portrait"),
    ("5:2", "5:2 超宽", "5:2 Ultrawide"),
    ("9:19.5", "9:19.5 竖屏", "9:19.5 Portrait"),
    ("19.5:9", "19.5:9 宽屏", "19.5:9 Widescreen"),
    ("9:20", "9:20 竖屏", "9:20 Portrait"),
    ("20:9", "20:9 宽屏", "20:9 Widescreen"),
    ("4:1", "4:1 全景", "4:1 Panorama"),
    ("1:4", "1:4 长条", "1:4 Tall"),
    ("8:1", "8:1 全景", "8:1 Panorama"),
    ("1:8", "1:8 长条", "1:8 Tall"),
    ("2.35:1", "2.35:1 超宽", "2.35:1 Ultrawide"),
];

/// 标签语言。TS 那边是字面量联合 'zh' | 'en'，Rust 这边用枚举把「只有两种」摆在类型上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelLang {
    #[default]
    Zh,
    En,
}

impl LabelLang {
    /// 认不出的语言一律回落中文。
    ///
    /// ★ 为什么是中文而不是英文：界面主体是中文，这个函数的调用方多半来自一个
    ///   没有做过语言校验的地方（前端参数、配置里的 locale）。宁可显示中文标签，
    ///   也不要因为一个 "zh-Hans" / "" / "en_US" 就退化成没有解释的原值。
    pub fn from_tag(tag: &str) -> Self {
        let normalised = tag.trim().to_ascii_lowercase();
        if normalised == "en" || normalised.starts_with("en-") || normalised.starts_with("en_") {
            Self::En
        } else {
            Self::Zh
        }
    }
}

/// 比例值 -> 标签；表里没有就原样返回（照 ratio-labels.ts:32-34 的回落）。
pub fn ratio_label<'a>(value: &'a str, lang: LabelLang) -> &'a str {
    match RATIO_LABELS.iter().find(|(ratio, _, _)| *ratio == value) {
        Some((_, zh, en)) => match lang {
            LabelLang::Zh => zh,
            LabelLang::En => en,
        },
        None => value,
    }
}

/// 语言还是字符串时的入口：ratio_label + LabelLang::from_tag 一把过。
pub fn ratio_label_in<'a>(value: &'a str, lang_tag: &str) -> &'a str {
    ratio_label(value, LabelLang::from_tag(lang_tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_the_source_row_count() {
        // ratio-labels.ts:2-29 一共 28 行。数目对不上就说明抄漏或抄重了一条。
        assert_eq!(RATIO_LABELS.len(), 28);
    }

    #[test]
    fn table_has_no_duplicate_keys() {
        for (index, (ratio, _, _)) in RATIO_LABELS.iter().enumerate() {
            for (other, _, _) in RATIO_LABELS.iter().skip(index + 1) {
                assert_ne!(ratio, other, "duplicate ratio key: {ratio:?}");
            }
        }
    }

    #[test]
    fn known_ratios_are_translated_both_ways() {
        assert_eq!(ratio_label("1:1", LabelLang::Zh), "1:1 方形");
        assert_eq!(ratio_label("1:1", LabelLang::En), "1:1 Square");
        assert_eq!(ratio_label("16:9", LabelLang::Zh), "16:9 宽屏");
        assert_eq!(ratio_label("16:9", LabelLang::En), "16:9 Widescreen");
        assert_eq!(ratio_label("auto", LabelLang::Zh), "自动");
        assert_eq!(ratio_label("auto", LabelLang::En), "Auto");
    }

    #[test]
    fn decimal_ratios_survive_verbatim() {
        assert_eq!(ratio_label("9:19.5", LabelLang::Zh), "9:19.5 竖屏");
        assert_eq!(ratio_label("2.35:1", LabelLang::En), "2.35:1 Ultrawide");
    }

    #[test]
    fn unknown_ratio_falls_back_to_the_value_itself() {
        assert_eq!(ratio_label("7:3", LabelLang::Zh), "7:3");
        assert_eq!(ratio_label("", LabelLang::En), "");
    }

    #[test]
    fn unknown_language_falls_back_to_chinese() {
        // "ench" 刻意选来验证「不是 en、也不以 en- 开头」就不会被当成英文。
        for tag in ["", "zh", "zh-CN", "fr", "ench", "  "] {
            assert_eq!(LabelLang::from_tag(tag), LabelLang::Zh, "tag {tag:?}");
        }
        for tag in ["en", "EN", "en-US", "en_US", " en "] {
            assert_eq!(LabelLang::from_tag(tag), LabelLang::En, "tag {tag:?}");
        }
        assert_eq!(ratio_label_in("1:1", "fr"), "1:1 方形");
        assert_eq!(ratio_label_in("1:1", "en-GB"), "1:1 Square");
    }
}
