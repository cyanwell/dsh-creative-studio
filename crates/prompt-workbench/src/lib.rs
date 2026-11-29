use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;

pub const ALL_CATEGORIES: &str = "全部";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterAppearance {
    #[serde(default)]
    pub hair: String,
    #[serde(default)]
    pub eyes: String,
    #[serde(default)]
    pub outfit: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub chest: String,
}

impl CharacterAppearance {
    fn is_blank(&self) -> bool {
        self.hair.trim().is_empty()
            && self.eyes.trim().is_empty()
            && self.outfit.trim().is_empty()
            && self.body.trim().is_empty()
            && self.chest.trim().is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCatalogEntry {
    pub zh: String,
    pub en: String,
    pub cat: String,
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub app: CharacterAppearance,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptStyleEntry {
    #[serde(alias = "en")]
    pub tag: String,
    #[serde(alias = "name")]
    pub zh: String,
    #[serde(default)]
    pub desc: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CharacterSource {
    #[default]
    Catalog,
    Custom,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCharacter {
    pub id: String,
    pub zh: String,
    pub en: String,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub appearance: CharacterAppearance,
    #[serde(default)]
    pub source: CharacterSource,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightedPromptTag {
    pub en: String,
    pub zh: String,
    pub category: String,
    pub weight: f32,
    #[serde(default)]
    pub nsfw: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptDensity {
    Compact,
    #[default]
    Normal,
    Complex,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NegativeLevel {
    #[default]
    Full,
    Compact,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptDraft {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub characters: Vec<PromptCharacter>,
    #[serde(default)]
    pub tags: Vec<WeightedPromptTag>,
    #[serde(default)]
    pub style: Option<PromptStyleEntry>,
    #[serde(default)]
    pub density: PromptDensity,
    #[serde(default)]
    pub negative_level: NegativeLevel,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub negative: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptOutput {
    pub positive: String,
    pub negative: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptOutputs {
    pub moss: PromptOutput,
    pub wai: PromptOutput,
    pub pony: PromptOutput,
    pub animagine: PromptOutput,
    pub krea: PromptOutput,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedPrompt {
    pub characters: Vec<PromptCharacter>,
    pub tags: Vec<WeightedPromptTag>,
    pub scene: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogCounts {
    pub tags: usize,
    pub characters: usize,
    pub styles: usize,
    pub categories: usize,
    pub nsfw_tags: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogStatus {
    NotImported,
    Imported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogState {
    pub status: CatalogStatus,
    pub counts: Option<CatalogCounts>,
}

impl CatalogState {
    pub fn not_imported() -> Self {
        Self {
            status: CatalogStatus::NotImported,
            counts: None,
        }
    }

    pub fn imported(catalog: &Catalog) -> Self {
        Self {
            status: CatalogStatus::Imported,
            counts: Some(catalog.counts()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptTagFilter {
    pub query: String,
    pub category: String,
    pub show_nsfw: bool,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPage<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    MissingFile { file: String },
    ReadFile { file: String, reason: String },
    InvalidJson { file: String, reason: String },
    InvalidSchema { file: String, reason: String },
    EmptyDataset { file: String },
    DuplicateRecord { file: String, key: String },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFile { file } => write!(f, "required file is missing: {file}"),
            Self::ReadFile { file, reason } => write!(f, "could not read {file}: {reason}"),
            Self::InvalidJson { file, reason } => write!(f, "invalid JSON in {file}: {reason}"),
            Self::InvalidSchema { file, reason } => write!(f, "invalid {file} schema: {reason}"),
            Self::EmptyDataset { file } => write!(f, "{file} contains no importable records"),
            Self::DuplicateRecord { file, key } => write!(f, "duplicate record in {file}: {key}"),
        }
    }
}

impl std::error::Error for ImportError {}

#[derive(Clone, Debug)]
pub struct Catalog {
    entries: Vec<PromptCatalogEntry>,
    styles: Vec<PromptStyleEntry>,
}

impl Catalog {
    pub fn new(
        entries: Vec<PromptCatalogEntry>,
        styles: Vec<PromptStyleEntry>,
    ) -> Result<Self, ImportError> {
        validate_entries(&entries, "catalog")?;
        validate_styles(&styles, "styles")?;
        if entries.is_empty() {
            return Err(ImportError::EmptyDataset {
                file: "tags_cn.json".into(),
            });
        }
        if styles.is_empty() {
            return Err(ImportError::EmptyDataset {
                file: "styles.json".into(),
            });
        }
        Ok(Self { entries, styles })
    }

    pub fn entries(&self) -> &[PromptCatalogEntry] {
        &self.entries
    }

    pub fn styles(&self) -> &[PromptStyleEntry] {
        &self.styles
    }

    pub fn characters(&self) -> Vec<PromptCharacter> {
        self.entries
            .iter()
            .filter(|entry| entry.cat == "角色")
            .map(character_from_entry)
            .collect()
    }

    pub fn counts(&self) -> CatalogCounts {
        let categories = self
            .entries
            .iter()
            .map(|entry| entry.cat.as_str())
            .collect::<BTreeSet<_>>();
        CatalogCounts {
            tags: self.entries.len(),
            characters: self
                .entries
                .iter()
                .filter(|entry| entry.cat == "角色")
                .count(),
            styles: self.styles.len(),
            categories: categories.len(),
            nsfw_tags: self.entries.iter().filter(|entry| entry.nsfw).count(),
        }
    }

    pub fn state(&self) -> CatalogState {
        CatalogState::imported(self)
    }

    pub fn find_style_by_tag(&self, tag: &str) -> Option<&PromptStyleEntry> {
        self.styles
            .iter()
            .find(|style| style.tag.eq_ignore_ascii_case(tag))
    }

    pub fn filter_tags(&self, filter: &PromptTagFilter) -> CatalogPage<PromptCatalogEntry> {
        let query = normalize_prompt_search(&filter.query);
        let mut matches = Vec::new();
        for entry in &self.entries {
            if entry.nsfw && !filter.show_nsfw {
                continue;
            }
            if filter.category != ALL_CATEGORIES
                && !filter.category.is_empty()
                && entry.cat != filter.category
            {
                continue;
            }
            if !query.is_empty() {
                let fields = [
                    entry.zh.as_str(),
                    entry.en.as_str(),
                    entry.sub.as_deref().unwrap_or(""),
                    entry.app.hair.as_str(),
                    entry.app.eyes.as_str(),
                    entry.app.outfit.as_str(),
                ];
                if !fields
                    .iter()
                    .any(|field| normalize_prompt_search(field).contains(&query))
                {
                    continue;
                }
            }
            matches.push(entry.clone());
        }
        page(matches, filter.page, filter.page_size)
    }

    pub fn filter_styles(
        &self,
        query: &str,
        page_index: usize,
        page_size: usize,
    ) -> CatalogPage<PromptStyleEntry> {
        let query = normalize_prompt_search(query);
        let matches = self
            .styles
            .iter()
            .filter(|style| {
                query.is_empty()
                    || normalize_prompt_search(&style.tag).contains(&query)
                    || normalize_prompt_search(&style.zh).contains(&query)
                    || normalize_prompt_search(style.desc.as_deref().unwrap_or("")).contains(&query)
            })
            .cloned()
            .collect();
        page(matches, page_index, page_size)
    }

    pub fn parse_prompt_text(&self, text: &str) -> ParsedPrompt {
        parse_prompt_text_with_options(text, self, false)
    }

    pub fn parse_prompt_text_with_nsfw(&self, text: &str, show_nsfw: bool) -> ParsedPrompt {
        parse_prompt_text_with_options(text, self, show_nsfw)
    }
}

fn page<T>(items: Vec<T>, page_index: usize, requested_size: usize) -> CatalogPage<T> {
    let total = items.len();
    let page_size = requested_size.max(1);
    let start = page_index.saturating_mul(page_size).min(total);
    let end = start.saturating_add(page_size).min(total);
    CatalogPage {
        items: items.into_iter().skip(start).take(end - start).collect(),
        total,
        page: page_index,
        page_size,
    }
}

fn validate_entries(entries: &[PromptCatalogEntry], file: &str) -> Result<(), ImportError> {
    for (index, entry) in entries.iter().enumerate() {
        if entry.zh.trim().is_empty() || entry.en.trim().is_empty() || entry.cat.trim().is_empty() {
            return Err(ImportError::InvalidSchema {
                file: file.into(),
                reason: format!("record {} requires non-empty zh, en, and cat", index + 1),
            });
        }
    }
    Ok(())
}

fn validate_styles(styles: &[PromptStyleEntry], file: &str) -> Result<(), ImportError> {
    for (index, style) in styles.iter().enumerate() {
        if style.tag.trim().is_empty() || style.zh.trim().is_empty() {
            return Err(ImportError::InvalidSchema {
                file: file.into(),
                reason: format!("record {} requires non-empty tag and zh", index + 1),
            });
        }
    }
    Ok(())
}

fn read_json(path: &Path, file: &str, required: bool) -> Result<Option<Value>, ImportError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ImportError::MissingFile { file: file.into() });
        }
        Err(error) => {
            return Err(ImportError::ReadFile {
                file: file.into(),
                reason: error.to_string(),
            });
        }
    };
    let value = serde_json::from_str(&text).map_err(|error| ImportError::InvalidJson {
        file: file.into(),
        reason: error.to_string(),
    })?;
    Ok(Some(value))
}

fn parse_tag_file(value: Value) -> Result<Vec<PromptCatalogEntry>, ImportError> {
    let records =
        value
            .get("tags")
            .and_then(Value::as_array)
            .ok_or_else(|| ImportError::InvalidSchema {
                file: "tags_cn.json".into(),
                reason: "expected an object containing a tags array".into(),
            })?;
    if records.is_empty() {
        return Err(ImportError::EmptyDataset {
            file: "tags_cn.json".into(),
        });
    }
    let mut entries = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let entry: PromptCatalogEntry =
            serde_json::from_value(record.clone()).map_err(|error| ImportError::InvalidSchema {
                file: "tags_cn.json".into(),
                reason: format!("record {}: {error}", index + 1),
            })?;
        entries.push(entry);
    }
    validate_entries(&entries, "tags_cn.json")?;
    Ok(entries)
}

fn parse_extra_characters(value: Value) -> Result<Vec<PromptCatalogEntry>, ImportError> {
    let records = value.as_array().ok_or_else(|| ImportError::InvalidSchema {
        file: "chars_extra.json".into(),
        reason: "expected an array of character records".into(),
    })?;
    let mut entries = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let entry: PromptCatalogEntry =
            serde_json::from_value(record.clone()).map_err(|error| ImportError::InvalidSchema {
                file: "chars_extra.json".into(),
                reason: format!("record {}: {error}", index + 1),
            })?;
        if entry.cat != "角色" {
            return Err(ImportError::InvalidSchema {
                file: "chars_extra.json".into(),
                reason: format!("record {} must use cat=角色", index + 1),
            });
        }
        entries.push(entry);
    }
    validate_entries(&entries, "chars_extra.json")?;
    Ok(entries)
}

fn parse_style_file(value: Value) -> Result<Vec<PromptStyleEntry>, ImportError> {
    let records = if let Some(array) = value.as_array() {
        array
    } else if let Some(array) = value.get("styles").and_then(Value::as_array) {
        array
    } else {
        return Err(ImportError::InvalidSchema {
            file: "styles.json".into(),
            reason: "expected an array or an object containing a styles array".into(),
        });
    };
    if records.is_empty() {
        return Err(ImportError::EmptyDataset {
            file: "styles.json".into(),
        });
    }
    let mut styles = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let style = if let Some(tag) = record.as_str() {
            PromptStyleEntry {
                tag: tag.into(),
                zh: tag.into(),
                desc: None,
            }
        } else {
            serde_json::from_value(record.clone()).map_err(|error| ImportError::InvalidSchema {
                file: "styles.json".into(),
                reason: format!("record {}: {error}", index + 1),
            })?
        };
        styles.push(style);
    }
    validate_styles(&styles, "styles.json")?;
    Ok(styles)
}

fn merge_character_appearance(
    entries: &mut [PromptCatalogEntry],
    value: Value,
) -> Result<(), ImportError> {
    let map = value
        .as_object()
        .ok_or_else(|| ImportError::InvalidSchema {
            file: "chars_app.json".into(),
            reason: "expected an object keyed by character English name".into(),
        })?;
    let mut indexes = HashMap::new();
    for (index, entry) in entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.cat == "角色")
    {
        indexes.insert(entry.en.to_lowercase(), index);
    }
    for (key, raw) in map {
        let Some(index) = indexes.get(&key.to_lowercase()).copied() else {
            return Err(ImportError::InvalidSchema {
                file: "chars_app.json".into(),
                reason: format!("appearance entry does not match a character: {key}"),
            });
        };
        let appearance_value = raw.get("app").unwrap_or(raw);
        let appearance: CharacterAppearance = serde_json::from_value(appearance_value.clone())
            .map_err(|error| ImportError::InvalidSchema {
                file: "chars_app.json".into(),
                reason: format!("appearance for {key}: {error}"),
            })?;
        if entries[index].app.is_blank() {
            entries[index].app = appearance;
        }
    }
    Ok(())
}

/// Imports user-selected local files only. No catalogue data is bundled in this crate.
/// Required: tags_cn.json ({"tags": [...]}) and styles.json (array or {"styles": [...]}).
/// Optional confirmed upstream data: chars_extra.json (character records) and chars_app.json (appearance map).
pub fn import_catalog_dir(path: impl AsRef<Path>) -> Result<Catalog, ImportError> {
    let root = path.as_ref();
    let tag_value = read_json(&root.join("tags_cn.json"), "tags_cn.json", true)?
        .expect("required JSON was checked");
    let style_value = read_json(&root.join("styles.json"), "styles.json", true)?
        .expect("required JSON was checked");
    let mut entries = parse_tag_file(tag_value)?;
    if let Some(value) = read_json(&root.join("chars_extra.json"), "chars_extra.json", false)? {
        entries.extend(parse_extra_characters(value)?);
    }
    if let Some(value) = read_json(&root.join("chars_app.json"), "chars_app.json", false)? {
        merge_character_appearance(&mut entries, value)?;
    }
    let styles = parse_style_file(style_value)?;
    Catalog::new(entries, styles)
}

pub fn normalize_prompt_search(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|character| {
            !character.is_whitespace() && !matches!(character, '_' | '-' | '(' | ')' | '（' | '）')
        })
        .collect()
}

pub fn character_from_entry(entry: &PromptCatalogEntry) -> PromptCharacter {
    PromptCharacter {
        id: entry.en.clone(),
        zh: entry.zh.clone(),
        en: entry.en.clone(),
        nsfw: entry.nsfw,
        appearance: entry.app.clone(),
        source: CharacterSource::Catalog,
    }
}

pub fn parse_prompt_text_with_options(
    text: &str,
    catalog: &Catalog,
    show_nsfw: bool,
) -> ParsedPrompt {
    let source = text.trim();
    if source.is_empty() {
        return ParsedPrompt::default();
    }

    let mut characters = Vec::new();
    let mut role_entries = catalog
        .entries
        .iter()
        .filter(|entry| entry.cat == "角色" && (show_nsfw || !entry.nsfw))
        .collect::<Vec<_>>();
    role_entries.sort_by_key(|entry| std::cmp::Reverse(entry.zh.chars().count()));
    let mut seen_characters = HashSet::new();
    for entry in role_entries {
        if source.contains(&entry.zh) && seen_characters.insert(entry.en.to_lowercase()) {
            characters.push(character_from_entry(entry));
            if characters.len() >= 16 {
                break;
            }
        }
    }

    let mut exact_by_english = HashMap::new();
    for entry in &catalog.entries {
        exact_by_english.insert(entry.en.to_lowercase(), entry);
    }
    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    for token in
        source.split(|character| matches!(character, ',' | '，' | '、' | ';' | '；' | '\n'))
    {
        let token = strip_weight_syntax(token.trim()).to_lowercase();
        if let Some(entry) = exact_by_english.get(&token) {
            if entry.cat != "角色"
                && (show_nsfw || !entry.nsfw)
                && seen_tags.insert(entry.en.to_lowercase())
            {
                tags.push(tag_for_entry(entry));
            }
        }
    }

    let mut ordered = catalog
        .entries
        .iter()
        .filter(|entry| {
            entry.cat != "角色" && entry.zh.chars().count() >= 2 && (show_nsfw || !entry.nsfw)
        })
        .collect::<Vec<_>>();
    ordered.sort_by_key(|entry| std::cmp::Reverse(entry.zh.chars().count()));
    let mut used = vec![false; source.len()];
    for entry in ordered {
        let mut match_range = None;
        for (start, _) in source.match_indices(&entry.zh) {
            let end = start + entry.zh.len();
            if !used[start..end].iter().any(|occupied| *occupied) {
                match_range = Some(start..end);
                break;
            }
        }
        if let Some(range) = match_range {
            if seen_tags.insert(entry.en.to_lowercase()) {
                tags.push(tag_for_entry(entry));
            }
            for index in range {
                used[index] = true;
            }
        }
        if tags.len() >= 64 {
            break;
        }
    }

    let scene = source
        .lines()
        .map(str::trim)
        .find_map(|line| {
            ["场景", "环境", "背景", "地点"].iter().find_map(|prefix| {
                let rest = line.strip_prefix(prefix)?;
                let rest = rest.strip_prefix('：').or_else(|| rest.strip_prefix(':'))?;
                Some(rest.trim().to_string())
            })
        })
        .unwrap_or_default();

    ParsedPrompt {
        characters,
        tags,
        scene,
    }
}

fn strip_weight_syntax(token: &str) -> &str {
    let Some(inner) = token
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
    else {
        return token;
    };
    if let Some((name, weight)) = inner.rsplit_once(':') {
        if !weight.is_empty()
            && weight
                .chars()
                .all(|character| character.is_ascii_digit() || character == '.')
        {
            return name;
        }
    }
    inner
}

fn tag_for_entry(entry: &PromptCatalogEntry) -> WeightedPromptTag {
    WeightedPromptTag {
        en: entry.en.clone(),
        zh: entry.zh.clone(),
        category: entry.cat.clone(),
        weight: 1.0,
        nsfw: entry.nsfw,
    }
}

fn unique_strings(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| {
            let normalized = value.to_lowercase();
            !normalized.trim().is_empty() && seen.insert(normalized)
        })
        .collect()
}

pub fn density_limits(density: PromptDensity) -> (usize, usize) {
    match density {
        PromptDensity::Compact => (8, 6),
        PromptDensity::Normal | PromptDensity::Complex => (usize::MAX, usize::MAX),
    }
}

fn normalize_weight(weight: f32) -> f32 {
    let safe = if weight.is_finite() { weight } else { 1.0 };
    (safe.mul_add(10.0, 0.0).round() / 10.0).clamp(0.1, 2.0)
}

fn weighted_tag_text(tag: &WeightedPromptTag) -> String {
    let name = tag.en.trim();
    if name.is_empty() {
        return String::new();
    }
    let weight = normalize_weight(tag.weight);
    if (weight - 1.0).abs() < 0.01 {
        name.to_string()
    } else {
        format!("({name}:{weight:.1})")
    }
}

fn appearance_values(appearance: &CharacterAppearance) -> Vec<String> {
    [
        &appearance.hair,
        &appearance.eyes,
        &appearance.outfit,
        &appearance.body,
        &appearance.chest,
    ]
    .iter()
    .map(|value| value.trim().to_string())
    .filter(|value| !value.is_empty())
    .collect()
}

fn appearance_entries(catalog: &Catalog) -> Vec<&PromptCatalogEntry> {
    let mut entries = catalog
        .entries
        .iter()
        .filter(|entry| entry.cat != "角色" && entry.zh.chars().count() >= 2)
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.zh.chars().count()));
    entries
}

fn appearance_tags(appearance: &CharacterAppearance, catalog: &Catalog) -> Vec<String> {
    let ordered = appearance_entries(catalog);
    let mut output = Vec::new();
    for value in appearance_values(appearance) {
        let mut found = Vec::new();
        for entry in &ordered {
            if value.contains(&entry.zh) {
                found.push(entry.en.clone());
                if found.len() >= 8 {
                    break;
                }
            }
        }
        if found.is_empty() {
            output.push(value);
        } else {
            output.extend(found);
        }
    }
    unique_strings(output)
}

fn allowed_tags(draft: &PromptDraft, catalog: &Catalog) -> Vec<WeightedPromptTag> {
    let mut tags = draft
        .tags
        .iter()
        .filter(|tag| draft.nsfw || !tag.nsfw)
        .cloned()
        .collect::<Vec<_>>();
    if let Some(style) = &draft.style {
        let canonical = catalog.find_style_by_tag(&style.tag).unwrap_or(style);
        tags.push(WeightedPromptTag {
            en: canonical.tag.clone(),
            zh: canonical.zh.clone(),
            category: "画风".into(),
            weight: 1.0,
            nsfw: false,
        });
    }
    let mut seen = HashSet::new();
    tags.into_iter()
        .filter(|tag| seen.insert(tag.en.to_lowercase()))
        .collect()
}

fn allowed_characters(draft: &PromptDraft) -> Vec<PromptCharacter> {
    draft
        .characters
        .iter()
        .filter(|character| draft.nsfw || !character.nsfw)
        .take(16)
        .cloned()
        .collect()
}

fn format_weighted_list(tags: &[WeightedPromptTag], limit: usize) -> Vec<String> {
    tags.iter()
        .take(limit)
        .map(weighted_tag_text)
        .filter(|value| !value.is_empty())
        .collect()
}

fn build_tagged_positive(
    draft: &PromptDraft,
    quality: &str,
    global_tags: &[WeightedPromptTag],
    catalog: &Catalog,
) -> String {
    let (per_character, global) = density_limits(draft.density);
    let characters = allowed_characters(draft);
    let mut words = vec![quality.to_string()];
    if characters.len() > 1 {
        words.push(format!("({}girls:1.45)", characters.len()));
    }
    for character in characters {
        if !character.en.is_empty() {
            words.push(format!("({})", character.en));
        }
        words.extend(
            appearance_tags(&character.appearance, catalog)
                .into_iter()
                .take(per_character),
        );
    }
    words.extend(format_weighted_list(global_tags, global));
    let mut result = unique_strings(words).join(", ");
    let normalized = result.to_lowercase().replace('_', " ");
    let has_chibi = normalized.contains("chibi");
    if has_chibi && allowed_characters(draft).len() <= 1 && !normalized.contains("solo") {
        result.push_str(", solo");
    }
    result
}

fn build_moss_positive(draft: &PromptDraft, tags: &[WeightedPromptTag]) -> String {
    let characters = allowed_characters(draft);
    let names = characters
        .iter()
        .map(|character| character.zh.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let style_text = draft
        .style
        .as_ref()
        .map(|style| style.zh.as_str())
        .unwrap_or("动漫风格，柔和光线，高细节");
    let head = if names.is_empty() {
        format!("画面主体：。{style_text}。")
    } else {
        format!("角色：{names}。{style_text}。")
    };
    let mut lines = vec![head];
    for character in characters {
        let selected = tags
            .iter()
            .filter(|tag| tag.category != "场景")
            .map(|tag| tag.zh.clone());
        let details = unique_strings(
            appearance_values(&character.appearance)
                .into_iter()
                .chain(selected),
        )
        .into_iter()
        .take(24)
        .collect::<Vec<_>>();
        lines.push(format!(
            "{}：{}。",
            character.zh,
            if details.is_empty() {
                "按角色设定呈现".into()
            } else {
                details.join("，")
            }
        ));
    }
    let scenes = unique_strings(
        tags.iter()
            .filter(|tag| tag.category == "场景")
            .map(|tag| tag.zh.clone()),
    )
    .into_iter()
    .take(8)
    .collect::<Vec<_>>();
    if !scenes.is_empty() {
        lines.push(format!("场景：{}。", scenes.join("，")));
    }
    lines.join("\n")
}

fn normalize_positive(text: &str) -> String {
    text.to_lowercase().replace('_', " ")
}

const NEGATIVE_FULL_MOSS: &str = "最差画质，低画质，普通画质，低分辨率，压缩噪点，模糊，错误的人体结构，畸形的手，多余的手指，缺失的手指，融合的手指，多出的肢体，缺失的肢体，长脖子，水印，签名，用户名，画师名，文字，标志，被裁切，出框，边框，马赛克，打码，遮挡";
const NEGATIVE_FULL_WAI: &str = "extra hands, multiple hands, mutated hands, malformed hands, deformed hands, worst quality, low quality, normal quality, lowres, jpeg artifacts, blurry, bad anatomy, bad hands, missing fingers, extra fingers, extra digits, fewer digits, fused fingers, deformed, disfigured, malformed limbs, extra limbs, missing limbs, long neck, watermark, signature, username, artist name, text, logo, cropped, out of frame, border, censored, mosaic censoring, bar censor";
const NEGATIVE_FULL_PONY: &str = "score_4, score_5, score_6, worst quality, low quality, lowres, bad anatomy, bad hands, missing fingers, extra digits, watermark, signature, text, username, artist name, jpeg artifacts, ugly, blurry, deformed";
const NEGATIVE_COMPACT_MOSS: &str =
    "最差画质，低画质，错误的人体结构，畸形的手，多余的手指，水印，文字";
const NEGATIVE_COMPACT_WAI: &str =
    "worst quality, low quality, bad anatomy, bad hands, extra fingers, watermark, text";
const NEGATIVE_COMPACT_PONY: &str = "score_4, score_5, score_6, worst quality, low quality, bad anatomy, bad hands, extra digits, watermark, text";
const NSFW_GUARDS_MOSS: &[&str] = &["裸体", "裸露", "上半身裸露", "乳头", "乳晕", "小穴", "性交"];
const NSFW_GUARDS_WAI: &[&str] = &[
    "nude", "naked", "topless", "nipples", "areola", "pussy", "sex",
];
const NSFW_GUARDS_PONY: &[&str] = &[
    "nude", "naked", "topless", "nipples", "areola", "pussy", "sex",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptFormat {
    Moss,
    Wai,
    Pony,
    Animagine,
    Krea,
}

const CENSOR_TRIGGERS: &[&str] = &[
    "uncensored",
    "no mosaic",
    "no_mosaic",
    "no censorship",
    "no_censorship",
    "无码",
    "无修正",
];
const NUDE_TRIGGERS: &[&str] = &[
    "nude", "naked", "topless", "nipples", "areola", "pussy", "裸体", "裸露", "乳头",
];
const CHIBI_TRIGGERS: &[&str] = &["chibi", "q版", "q 版"];
const MONO_TRIGGERS: &[&str] = &["monochrome", "greyscale", "grayscale", "单色", "灰度"];

pub fn adapt_negative_prompt(
    text: &str,
    format: PromptFormat,
    positive_text: &str,
    nsfw: bool,
    extra_negative: &str,
) -> String {
    if text.is_empty() && extra_negative.is_empty() {
        return String::new();
    }
    let effective = match format {
        PromptFormat::Animagine => PromptFormat::Wai,
        other => other,
    };
    let normalized_positive = normalize_positive(positive_text);
    let mut dropped = HashSet::new();
    let is_moss = effective == PromptFormat::Moss;
    for (triggers, english, chinese) in [
        (
            CENSOR_TRIGGERS,
            &["censored", "mosaic censoring", "bar censor"][..],
            &["马赛克", "打码", "遮挡"][..],
        ),
        (
            NUDE_TRIGGERS,
            &["nude", "nipples", "topless", "naked"][..],
            &["裸体", "裸露", "乳头"][..],
        ),
        (CHIBI_TRIGGERS, &["chibi"][..], &["Q版", "q版"][..]),
        (
            MONO_TRIGGERS,
            &[
                "colorful",
                "color",
                "bad color",
                "saturated",
                "oversaturated",
            ][..],
            &["彩色", "鲜艳"][..],
        ),
    ] {
        if triggers
            .iter()
            .any(|trigger| normalized_positive.contains(&normalize_positive(trigger)))
        {
            dropped.extend(
                if is_moss { chinese } else { english }
                    .iter()
                    .map(|term| term.to_lowercase()),
            );
        }
    }
    let positives = normalized_positive.chars().fold(
        (String::new(), Vec::<String>::new()),
        |(mut current, mut tokens), character| {
            if character.is_ascii_alphanumeric() || matches!(character, '\u{3400}'..='\u{9fff}') {
                current.push(character);
            } else if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            (current, tokens)
        },
    );
    let mut positive_tokens = positives.1;
    if !positives.0.is_empty() {
        positive_tokens.push(positives.0);
    }
    let positive_tokens = positive_tokens.into_iter().collect::<HashSet<_>>();

    let (separator, guards): (&str, &[&str]) = match effective {
        PromptFormat::Moss => ("，", NSFW_GUARDS_MOSS),
        PromptFormat::Pony => (", ", NSFW_GUARDS_PONY),
        PromptFormat::Krea => (", ", &[]),
        PromptFormat::Wai | PromptFormat::Animagine => (", ", NSFW_GUARDS_WAI),
    };
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for token in text
        .split(|character| character == ',' || character == '，')
        .chain(extra_negative.split(|character| character == ',' || character == '，'))
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        let key = token.to_lowercase();
        let normalized_key = normalize_positive(token)
            .replace(['(', ')'], "")
            .trim()
            .to_string();
        if seen.contains(&key)
            || dropped.contains(&key)
            || positive_tokens.contains(&normalized_key)
        {
            continue;
        }
        seen.insert(key);
        result.push(token.to_string());
    }
    if !nsfw {
        for guard in guards {
            let key = guard.to_lowercase();
            if seen.insert(key) {
                result.push((*guard).to_string());
            }
        }
    }
    result.join(separator)
}

fn negative_base(level: NegativeLevel, format: PromptFormat) -> &'static str {
    match (level, format) {
        (NegativeLevel::Off, _) => "",
        (NegativeLevel::Compact, PromptFormat::Moss) => NEGATIVE_COMPACT_MOSS,
        (NegativeLevel::Compact, PromptFormat::Pony) => NEGATIVE_COMPACT_PONY,
        (NegativeLevel::Compact, PromptFormat::Wai | PromptFormat::Animagine) => {
            NEGATIVE_COMPACT_WAI
        }
        (NegativeLevel::Full, PromptFormat::Moss) => NEGATIVE_FULL_MOSS,
        (NegativeLevel::Full, PromptFormat::Pony) => NEGATIVE_FULL_PONY,
        (NegativeLevel::Full, PromptFormat::Wai | PromptFormat::Animagine) => NEGATIVE_FULL_WAI,
        (_, PromptFormat::Krea) => "",
    }
}

fn build_negative(draft: &PromptDraft, format: PromptFormat, positive_blob: &str) -> String {
    if draft.negative_level == NegativeLevel::Off || format == PromptFormat::Krea {
        return String::new();
    }
    adapt_negative_prompt(
        negative_base(draft.negative_level, format),
        format,
        positive_blob,
        draft.nsfw,
        &draft.negative,
    )
}

fn build_krea_positive(
    draft: &PromptDraft,
    tags: &[WeightedPromptTag],
    catalog: &Catalog,
) -> String {
    let characters = allowed_characters(draft);
    let names = characters
        .iter()
        .map(|character| character.en.replace('_', " "))
        .collect::<Vec<_>>();
    let mut head = "A detailed anime illustration".to_string();
    match names.len() {
        1 => head.push_str(&format!(" of {}", names[0])),
        2 => head.push_str(&format!(" of {} and {}", names[0], names[1])),
        count if count > 2 => head.push_str(&format!(
            " of {} and {}",
            names[..names.len() - 1].join(", "),
            names[names.len() - 1]
        )),
        _ => {}
    }
    let mut parts = vec![head];
    let details = characters
        .iter()
        .filter_map(|character| {
            let features = appearance_tags(&character.appearance, catalog)
                .into_iter()
                .take(18)
                .map(|value| value.replace('_', " "))
                .collect::<Vec<_>>();
            if features.is_empty() {
                None
            } else {
                Some(format!(
                    "{}, {}",
                    character.en.replace('_', " "),
                    features.join(", ")
                ))
            }
        })
        .collect::<Vec<_>>();
    if !details.is_empty() {
        parts.push(format!("Character details: {}", details.join("; ")));
    }
    let scene = tags
        .iter()
        .filter(|tag| tag.category == "场景" || tag.category == "画风")
        .take(10)
        .map(|tag| tag.en.replace('_', " "))
        .collect::<Vec<_>>();
    if !scene.is_empty() {
        parts.push(format!("Scene and style: {}", scene.join(", ")));
    }
    let other = tags
        .iter()
        .filter(|tag| tag.category != "场景" && tag.category != "画风")
        .take(10)
        .map(|tag| tag.en.replace('_', " "))
        .collect::<Vec<_>>();
    if !other.is_empty() {
        parts.push(format!("Details: {}", other.join(", ")));
    }
    parts.push("Soft lighting, clean lineart, high detail, full body composition".into());
    format!("{}.", parts.join(". "))
}

pub fn compile_prompt(draft: &PromptDraft, catalog: &Catalog) -> PromptOutputs {
    compile_prompt_with_negative(draft, catalog, true)
}

pub fn compile_prompt_with_negative(
    draft: &PromptDraft,
    catalog: &Catalog,
    include_negative: bool,
) -> PromptOutputs {
    let tags = allowed_tags(draft, catalog);
    let positives = PromptOutputs {
        moss: PromptOutput {
            positive: build_moss_positive(draft, &tags),
            negative: String::new(),
        },
        wai: PromptOutput {
            positive: build_tagged_positive(
                draft,
                "masterpiece, best quality, amazing quality",
                &tags,
                catalog,
            ),
            negative: String::new(),
        },
        pony: PromptOutput {
            positive: build_tagged_positive(
                draft,
                "score_9, score_8_up, score_7_up, source_anime, rating_explicit",
                &tags,
                catalog,
            ),
            negative: String::new(),
        },
        animagine: PromptOutput {
            positive: build_tagged_positive(
                draft,
                "masterpiece, best quality, very aesthetic, absurdres",
                &tags,
                catalog,
            ),
            negative: String::new(),
        },
        krea: PromptOutput {
            positive: build_krea_positive(draft, &tags, catalog),
            negative: String::new(),
        },
    };
    if !include_negative || draft.negative_level == NegativeLevel::Off {
        return positives;
    }
    let positive_blob = [
        positives.moss.positive.as_str(),
        positives.wai.positive.as_str(),
        positives.pony.positive.as_str(),
        positives.animagine.positive.as_str(),
        positives.krea.positive.as_str(),
    ]
    .join(" ");
    let single_character = allowed_characters(draft).len() <= 1;
    let anti_single =
        "2girls, multiple_girls, split_screen, character_sheet, duplicate, multiple views";
    let mut outputs = positives;
    outputs.moss.negative = build_negative(draft, PromptFormat::Moss, &positive_blob);
    outputs.wai.negative = build_negative(draft, PromptFormat::Wai, &positive_blob);
    outputs.pony.negative = build_negative(draft, PromptFormat::Pony, &positive_blob);
    outputs.animagine.negative = build_negative(draft, PromptFormat::Animagine, &positive_blob);
    if single_character && !outputs.animagine.negative.is_empty() {
        outputs.animagine.negative.push_str(", ");
        outputs.animagine.negative.push_str(anti_single);
    }
    outputs
}

pub fn add_catalog_tag(draft: &PromptDraft, entry: &PromptCatalogEntry) -> PromptDraft {
    if entry.cat == "角色"
        || (entry.nsfw && !draft.nsfw)
        || draft.tags.iter().any(|tag| tag.en == entry.en)
    {
        return draft.clone();
    }
    let mut updated = draft.clone();
    updated.tags.push(tag_for_entry(entry));
    updated
}

pub fn update_tag_weight(
    tags: &[WeightedPromptTag],
    en: &str,
    weight: f32,
) -> Vec<WeightedPromptTag> {
    tags.iter()
        .map(|tag| {
            let mut updated = tag.clone();
            if tag.en == en {
                updated.weight = normalize_weight(weight);
            }
            updated
        })
        .collect()
}

pub fn remove_prompt_tag(tags: &[WeightedPromptTag], en: &str) -> Vec<WeightedPromptTag> {
    tags.iter().filter(|tag| tag.en != en).cloned().collect()
}

pub fn create_custom_character(
    name: &str,
    appearance: CharacterAppearance,
) -> Option<PromptCharacter> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return None;
    }
    let slug = clean_name
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    Some(PromptCharacter {
        id: format!("custom:{slug}"),
        zh: clean_name.into(),
        en: clean_name.into(),
        nsfw: false,
        appearance,
        source: CharacterSource::Custom,
    })
}

pub fn create_custom_style(tag: &str, zh: &str, desc: Option<&str>) -> Option<PromptStyleEntry> {
    let tag = tag.trim();
    let zh = zh.trim();
    if tag.is_empty() || zh.is_empty() {
        return None;
    }
    Some(PromptStyleEntry {
        tag: tag.into(),
        zh: zh.into(),
        desc: desc
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceField {
    Hair,
    Eyes,
    Outfit,
    Body,
    Chest,
}

pub fn update_character_appearance(
    character: &PromptCharacter,
    field: AppearanceField,
    value: &str,
) -> PromptCharacter {
    let mut updated = character.clone();
    let value = value.trim().to_string();
    match field {
        AppearanceField::Hair => updated.appearance.hair = value,
        AppearanceField::Eyes => updated.appearance.eyes = value,
        AppearanceField::Outfit => updated.appearance.outfit = value,
        AppearanceField::Body => updated.appearance.body = value,
        AppearanceField::Chest => updated.appearance.chest = value,
    }
    updated
}
