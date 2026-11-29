use prompt_workbench::{
    adapt_negative_prompt, add_catalog_tag, compile_prompt, compile_prompt_with_negative,
    create_custom_character, create_custom_style, import_catalog_dir,
    parse_prompt_text_with_options, remove_prompt_tag, update_tag_weight, AppearanceField, Catalog,
    CatalogState, CatalogStatus, CharacterAppearance, CharacterSource, ImportError, NegativeLevel,
    PromptCatalogEntry, PromptCharacter, PromptDensity, PromptDraft, PromptFormat,
    PromptStyleEntry, PromptTagFilter, WeightedPromptTag,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

fn appearance(hair: &str) -> CharacterAppearance {
    CharacterAppearance {
        hair: hair.into(),
        ..CharacterAppearance::default()
    }
}

fn entry(zh: &str, en: &str, cat: &str, nsfw: bool) -> PromptCatalogEntry {
    PromptCatalogEntry {
        zh: zh.into(),
        en: en.into(),
        cat: cat.into(),
        sub: None,
        nsfw,
        app: CharacterAppearance::default(),
    }
}

fn catalog() -> Catalog {
    let role = PromptCatalogEntry {
        app: appearance("青色短发"),
        ..entry("青衣人", "sample_person", "角色", false)
    };
    Catalog::new(
        vec![
            entry("青色短发", "short_blue_hair", "外形", false),
            entry("短发", "short_hair", "外形", false),
            entry("屋顶", "rooftop", "场景", false),
            entry("成人向", "adult_theme", "内容", true),
            role,
        ],
        vec![PromptStyleEntry {
            tag: "line_art".into(),
            zh: "线稿风".into(),
            desc: None,
        }],
    )
    .unwrap()
}

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "prompt-workbench-{label}-{}-{id}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn write(path: &Path, name: &str, contents: &str) {
    fs::write(path.join(name), contents).unwrap();
}

#[test]
fn import_reads_required_and_confirmed_optional_files_without_bundling_data() {
    let root = temp_dir("import");
    write(
        &root,
        "tags_cn.json",
        r#"{"tags":[
        {"zh":"纸灯","en":"paper_lantern","cat":"道具"},
        {"zh":"青衣人","en":"sample_person","cat":"角色"}
    ]}"#,
    );
    write(
        &root,
        "styles.json",
        r#"{"styles":[{"tag":"line_art","zh":"线稿风"}]}"#,
    );
    write(
        &root,
        "chars_extra.json",
        r#"[
        {"zh":"灰衣人","en":"extra_person","cat":"角色","app":{"hair":"灰色短发"}}
    ]"#,
    );
    write(
        &root,
        "chars_app.json",
        r#"{"sample_person":{"hair":"青色短发"}}"#,
    );

    let imported = import_catalog_dir(&root).unwrap();
    let counts = imported.counts();
    assert_eq!(counts.tags, 3);
    assert_eq!(counts.characters, 2);
    assert_eq!(counts.styles, 1);
    assert_eq!(imported.characters()[0].appearance.hair, "青色短发");
    assert_eq!(imported.state().status, CatalogStatus::Imported);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn import_errors_are_explicit_and_empty_input_never_becomes_imported() {
    let missing =
        std::env::temp_dir().join(format!("prompt-workbench-missing-{}", std::process::id()));
    assert!(
        matches!(import_catalog_dir(missing), Err(ImportError::MissingFile { file }) if file == "tags_cn.json")
    );
    assert_eq!(CatalogState::not_imported().counts, None);
    assert_eq!(
        CatalogState::not_imported().status,
        CatalogStatus::NotImported
    );

    let root = temp_dir("empty");
    write(&root, "tags_cn.json", r#"{"tags":[]}"#);
    write(&root, "styles.json", "[]");
    assert!(
        matches!(import_catalog_dir(&root), Err(ImportError::EmptyDataset { file }) if file == "tags_cn.json")
    );
    fs::remove_dir_all(root).unwrap();

    let root = temp_dir("invalid-json");
    write(&root, "tags_cn.json", "{");
    write(&root, "styles.json", "[]");
    assert!(
        matches!(import_catalog_dir(&root), Err(ImportError::InvalidJson { file, .. }) if file == "tags_cn.json")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn filtering_normalizes_search_and_applies_category_nsfw_and_paging() {
    let catalog = catalog();
    let page = catalog.filter_tags(&PromptTagFilter {
        query: "Short-Blue_Hair".into(),
        category: "外形".into(),
        show_nsfw: false,
        page: 0,
        page_size: 1,
    });
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].en, "short_blue_hair");
    assert_eq!(page.page_size, 1);

    let hidden = catalog.filter_tags(&PromptTagFilter {
        query: "adult theme".into(),
        category: "全部".into(),
        show_nsfw: false,
        page: 0,
        page_size: 10,
    });
    assert_eq!(hidden.total, 0);
    let visible = catalog.filter_tags(&PromptTagFilter {
        query: "adult theme".into(),
        category: "全部".into(),
        show_nsfw: true,
        page: 0,
        page_size: 10,
    });
    assert_eq!(visible.items[0].en, "adult_theme");
    assert_eq!(catalog.filter_styles("line-art", 0, 10).total, 1);
    assert!(catalog.parse_prompt_text("成人向").tags.is_empty());
    assert_eq!(
        catalog.parse_prompt_text_with_nsfw("成人向", true).tags[0].en,
        "adult_theme"
    );
}

#[test]
fn parser_matches_weighted_english_and_longest_non_overlapping_chinese_tags() {
    let catalog = catalog();
    let parsed = parse_prompt_text_with_options(
        "青衣人, (short_blue_hair:1.2), 青色短发\n场景：屋顶",
        &catalog,
        false,
    );
    assert_eq!(parsed.characters.len(), 1);
    assert_eq!(parsed.characters[0].en, "sample_person");
    assert_eq!(
        parsed
            .tags
            .iter()
            .filter(|tag| tag.en == "short_blue_hair")
            .count(),
        1
    );
    assert!(!parsed.tags.iter().any(|tag| tag.en == "short_hair"));
    assert!(parsed.tags.iter().any(|tag| tag.en == "rooftop"));
    assert_eq!(parsed.scene, "屋顶");
    assert!(parse_prompt_text_with_options(" ", &catalog, true)
        .tags
        .is_empty());
}

#[test]
fn compiler_returns_all_five_outputs_and_respects_density_and_style() {
    let catalog = catalog();
    let mut draft = PromptDraft {
        characters: vec![PromptCharacter {
            id: "custom:sample-person".into(),
            zh: "青衣人".into(),
            en: "sample_person".into(),
            nsfw: false,
            appearance: appearance("青色短发"),
            source: CharacterSource::Custom,
        }],
        tags: vec![WeightedPromptTag {
            en: "rooftop".into(),
            zh: "屋顶".into(),
            category: "场景".into(),
            weight: 1.6,
            nsfw: false,
        }],
        style: Some(PromptStyleEntry {
            tag: "LINE_ART".into(),
            zh: "线稿风".into(),
            desc: None,
        }),
        density: PromptDensity::Compact,
        negative_level: NegativeLevel::Compact,
        ..PromptDraft::default()
    };
    let outputs = compile_prompt(&draft, &catalog);
    assert!(outputs.moss.positive.contains("角色：青衣人"));
    assert!(outputs.moss.positive.contains("线稿风"));
    assert!(outputs.wai.positive.contains("short_blue_hair"));
    assert!(outputs.wai.positive.contains("(rooftop:1.6)"));
    assert!(outputs.pony.positive.starts_with("score_9"));
    assert!(outputs.animagine.positive.contains("very aesthetic"));
    assert!(outputs
        .krea
        .positive
        .contains("A detailed anime illustration"));
    assert!(outputs.wai.negative.contains("nude"));
    assert!(outputs.krea.negative.is_empty());

    draft.negative_level = NegativeLevel::Off;
    let off = compile_prompt(&draft, &catalog);
    assert!(off.moss.negative.is_empty());
    assert!(off.animagine.negative.is_empty());
    assert!(compile_prompt_with_negative(&draft, &catalog, false)
        .wai
        .negative
        .is_empty());
}

#[test]
fn compact_density_caps_global_tags_and_complex_keeps_all() {
    let catalog = catalog();
    let tags = (0..8)
        .map(|index| WeightedPromptTag {
            en: format!("detail_{index}"),
            zh: format!("细节{index}"),
            category: "细节".into(),
            weight: 1.0,
            nsfw: false,
        })
        .collect();
    let mut draft = PromptDraft {
        tags,
        density: PromptDensity::Compact,
        ..PromptDraft::default()
    };
    let compact = compile_prompt(&draft, &catalog);
    assert!(compact.wai.positive.contains("detail_5"));
    assert!(!compact.wai.positive.contains("detail_6"));

    draft.density = PromptDensity::Complex;
    assert!(compile_prompt(&draft, &catalog)
        .wai
        .positive
        .contains("detail_7"));
}

#[test]
fn nsfw_toggle_filters_sensitive_tags_and_guards_negative_outputs() {
    let catalog = catalog();
    let mut draft = PromptDraft {
        tags: vec![WeightedPromptTag {
            en: "adult_theme".into(),
            zh: "成人向".into(),
            category: "内容".into(),
            weight: 1.0,
            nsfw: true,
        }],
        ..PromptDraft::default()
    };
    let safe = compile_prompt(&draft, &catalog);
    assert!(!safe.wai.positive.contains("adult_theme"));
    assert!(safe.wai.negative.contains("nude"));

    draft.nsfw = true;
    let enabled = compile_prompt(&draft, &catalog);
    assert!(enabled.wai.positive.contains("adult_theme"));
    assert!(!enabled.wai.negative.contains("nude"));
}

#[test]
fn negative_adaptation_removes_conflicts_and_keeps_custom_terms() {
    let adapted = adapt_negative_prompt(
        "censored, watermark, watermark",
        PromptFormat::Wai,
        "uncensored, clean image",
        true,
        "extra blur, watermark",
    );
    assert!(!adapted.contains("censored"));
    assert_eq!(adapted.matches("watermark").count(), 1);
    assert!(adapted.contains("extra blur"));
}

#[test]
fn custom_characters_styles_and_tag_edits_are_pure_value_operations() {
    let catalog = catalog();
    let draft = PromptDraft::default();
    let sensitive = catalog
        .entries()
        .iter()
        .find(|entry| entry.en == "adult_theme")
        .unwrap();
    assert!(add_catalog_tag(&draft, sensitive).tags.is_empty());

    let character = create_custom_character("  Sample Person  ", appearance("青色短发")).unwrap();
    assert_eq!(character.id, "custom:sample-person");
    assert_eq!(character.source, CharacterSource::Custom);
    assert!(create_custom_character("  ", CharacterAppearance::default()).is_none());
    let style = create_custom_style(" my_style ", " 我的风格 ", Some(" description ")).unwrap();
    assert_eq!(style.tag, "my_style");
    assert_eq!(style.desc.as_deref(), Some("description"));
    let changed =
        prompt_workbench::update_character_appearance(&character, AppearanceField::Eyes, "绿色");
    assert_eq!(changed.appearance.eyes, "绿色");
    assert_eq!(character.appearance.eyes, "");

    let tags = vec![WeightedPromptTag {
        en: "rooftop".into(),
        zh: "屋顶".into(),
        category: "场景".into(),
        weight: 1.0,
        nsfw: false,
    }];
    assert_eq!(update_tag_weight(&tags, "rooftop", 9.0)[0].weight, 2.0);
    assert_eq!(update_tag_weight(&tags, "rooftop", f32::NAN)[0].weight, 1.0);
    assert!(remove_prompt_tag(&tags, "rooftop").is_empty());
}
