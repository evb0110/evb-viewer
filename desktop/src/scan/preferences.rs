//! The saved scan cleanup choices, `<profile>/scan-cleanup-settings.json` (schema 2): only the
//! reader's document-wide preferences. Per-document choices stay in memory while a file is open and
//! are never saved to disk. The old app's `documentOverrides`, and any other block or setting this
//! app does not know, are not used and stay in the file unchanged on every write. Without a
//! `documentOverrides` object the old app drops the whole file, so one is always written. A file that cannot
//! be read is moved aside as `<file>.<ms>.corrupt` and the defaults are used, as at BASE.
use super::settings::{
    Alignment, Binarization, Despeckle, Half, MARGIN_MAX_MM, Margins, Options, PageLayout,
    PageOverride, ReadingOrder,
};
use crate::store::fsio;
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const FILE_NAME: &str = "scan-cleanup-settings.json";
const SCHEMA: u64 = 2;
/// Schema 1 predates the `ink` alignment: a stored `top-center` was that era's default.
const PRE_INK_SCHEMA: u64 = 1;
const DOCUMENTS: &str = "documentOverrides";

/// Values this app does not know, as the exact text the file holds.
type Unknown = BTreeMap<String, Box<RawValue>>;

/// The file as read: the document-wide preferences, and what else it holds.
#[derive(Clone, Debug, Default)]
pub struct Saved {
    pub preferences: Options,
    other_settings: Unknown,
    other_blocks: Unknown,
}

/// The file as written.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File<'a> {
    schema_version: u64,
    settings: Settings<'a>,
    #[serde(flatten)]
    other: &'a Unknown,
}

#[derive(Serialize)]
struct Settings<'a> {
    #[serde(flatten)]
    known: Value,
    #[serde(flatten)]
    other: &'a Unknown,
}

/// Settings that `preferences` reads and `preferences_value` does not always write.
const REPLACED_SETTINGS: [&str; 3] = ["autoDewarpDepth", "marginMm", "despeckle"];

fn choice<T: serde::de::DeserializeOwned>(value: &Value, fallback: T) -> T {
    serde_json::from_value(value.clone()).unwrap_or(fallback)
}

fn margins(value: &Value, fallback: Margins) -> Margins {
    let side = |key: &str, fallback: f64| {
        value[key]
            .as_f64()
            .filter(|v| v.is_finite())
            .map_or(fallback, |v| v.clamp(0.0, MARGIN_MAX_MM))
    };
    Margins {
        left_mm: side("leftMm", fallback.left_mm),
        top_mm: side("topMm", fallback.top_mm),
        right_mm: side("rightMm", fallback.right_mm),
        bottom_mm: side("bottomMm", fallback.bottom_mm),
    }
}

/// `decodeScanCleanupGlobalPreferences`: each value its own, a bad one its default.
fn preferences(stored: &Value, pre_ink: bool) -> Options {
    let d = Options::default();
    let flag = |key: &str, fallback: bool| stored[key].as_bool().unwrap_or(fallback);
    let legacy = stored["marginMm"]
        .as_f64()
        .filter(|v| v.is_finite())
        .map(|v| Margins::all(v.clamp(0.0, MARGIN_MAX_MM)));
    let alignment: Alignment = choice(&stored["pageAlignment"], d.page_alignment);
    let alignment = if pre_ink && alignment == Alignment::TopCenter {
        d.page_alignment
    } else {
        alignment
    };
    let despeckle = match stored["despeckle"].as_bool() {
        _ if serde_json::from_value::<Despeckle>(stored["despeckleLevel"].clone()).is_ok() => {
            choice(&stored["despeckleLevel"], d.despeckle_level)
        }
        Some(true) => Despeckle::Normal,
        Some(false) => Despeckle::Off,
        None => d.despeckle_level,
    };
    Options {
        preserve_original_quality: flag("preserveOriginalQuality", d.preserve_original_quality),
        binarization: choice::<Binarization>(&stored["binarization"], d.binarization),
        normalize_illumination: flag("normalizeIllumination", d.normalize_illumination),
        reading_order: if stored["readingOrder"] == "rtl" {
            ReadingOrder::Rtl
        } else {
            ReadingOrder::Ltr
        },
        thickness: stored["thickness"]
            .as_f64()
            .filter(|v| v.is_finite())
            .map_or(d.thickness, |v| v.trunc().clamp(-5.0, 5.0) as i8),
        crop: flag("crop", d.crop),
        match_page_size: flag("matchPageSize", d.match_page_size),
        page_alignment: alignment,
        margins_mm: margins(&stored["marginsMm"], legacy.unwrap_or(d.margins_mm)),
        despeckle_level: despeckle,
        auto_dewarp: flag("autoDewarp", d.auto_dewarp),
        auto_dewarp_depth: stored["autoDewarpDepth"]
            .as_f64()
            .filter(|v| (0.5..=4.0).contains(v)),
        skip_blank_pages: flag("skipBlankPages", d.skip_blank_pages),
        ..d
    }
}

/// The file's `settings` object for `options`' document-wide preferences.
pub(crate) fn preferences_value(options: &Options) -> Value {
    let mut value = json!({
        "preserveOriginalQuality": options.preserve_original_quality,
        "binarization": options.binarization,
        "normalizeIllumination": options.normalize_illumination,
        "readingOrder": options.reading_order,
        "thickness": options.thickness,
        "crop": options.crop,
        "matchPageSize": options.match_page_size,
        "pageAlignment": options.page_alignment,
        "marginsMm": options.margins_mm,
        "despeckleLevel": options.despeckle_level,
        "autoDewarp": options.auto_dewarp,
        "skipBlankPages": options.skip_blank_pages,
    });
    if let Some(depth) = options.auto_dewarp_depth {
        value["autoDewarpDepth"] = json!(depth);
    }
    value
}

/// Migrates a schema-1 `settings` object to schema-2 semantics before upgrading `schemaVersion`:
/// a present legacy `top-center` alignment was schema 1's default and becomes `ink`, while an
/// absent `pageAlignment` stays absent so missing-key fills can still apply.
pub(crate) fn migrate_pre_ink_settings(settings: &mut serde_json::Map<String, Value>) {
    if let Some(value) = settings.get("pageAlignment")
        && serde_json::from_value::<Alignment>(value.clone()).ok() == Some(Alignment::TopCenter)
    {
        settings.insert(
            "pageAlignment".into(),
            json!(Options::default().page_alignment),
        );
    }
}

/// Decodes only the document-wide scan cleanup preferences from a schema 1 or 2 file.
pub(crate) fn decode_general(value: &Value) -> Option<Options> {
    let schema = value.get("schemaVersion")?.as_u64()?;
    if schema != SCHEMA && schema != PRE_INK_SCHEMA {
        return None;
    }
    let settings = value.get("settings")?.as_object()?;
    Some(preferences(
        &Value::Object(settings.clone()),
        schema == PRE_INK_SCHEMA,
    ))
}

/// Decodes a schema 1 or 2 preferences file, keeping what it does not know as it is.
fn decode(bytes: &[u8]) -> Option<Saved> {
    let preferences = decode_general(&serde_json::from_slice(bytes).ok()?)?;
    let mut other_blocks: Unknown = serde_json::from_slice(bytes).ok()?;
    other_blocks.remove("schemaVersion");
    let settings = other_blocks.remove("settings")?;
    let mut other_settings: Unknown = serde_json::from_str(settings.get()).ok()?;
    let known = preferences_value(&preferences);
    other_settings
        .retain(|key, _| known.get(key).is_none() && !REPLACED_SETTINGS.contains(&key.as_str()));
    Some(Saved {
        preferences,
        other_settings,
        other_blocks,
    })
}

pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE_NAME)
}

/// Reads the file. A missing file starts with defaults; a corrupt or unsupported file is moved
/// aside and defaults are used. Any other I/O error is returned so callers do not treat an
/// unreadable file as empty and overwrite saved preferences.
pub fn load(profile: &Path, now_ms: f64) -> std::io::Result<Saved> {
    let file = path(profile);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if fsio::is_missing(&error) => return Ok(Saved::default()),
        Err(error) => return Err(error),
    };
    match decode(&bytes) {
        Some(saved) => Ok(saved),
        None => {
            let _ = std::fs::rename(
                &file,
                PathBuf::from(format!("{}.{now_ms:.0}.corrupt", file.display())),
            );
            Ok(Saved::default())
        }
    }
}

/// Merges edits made before `loaded` arrived (compared against `Options::default()`) on top of
/// `loaded`, keeping stored preferences for every field the user did not touch while loading.
pub fn merge_edits(loaded: &Options, edited: &Options) -> Options {
    let base = Options::default();
    let mut merged = loaded.clone();
    if edited.preserve_original_quality != base.preserve_original_quality {
        merged.preserve_original_quality = edited.preserve_original_quality;
    }
    if edited.layout_mode != base.layout_mode {
        merged.layout_mode = edited.layout_mode;
    }
    if edited.output_mode != base.output_mode {
        merged.output_mode = edited.output_mode;
    }
    if edited.binarization != base.binarization {
        merged.binarization = edited.binarization;
    }
    if edited.normalize_illumination != base.normalize_illumination {
        merged.normalize_illumination = edited.normalize_illumination;
    }
    if edited.thickness != base.thickness {
        merged.thickness = edited.thickness;
    }
    if edited.crop != base.crop {
        merged.crop = edited.crop;
    }
    if edited.match_page_size != base.match_page_size {
        merged.match_page_size = edited.match_page_size;
    }
    if edited.page_alignment != base.page_alignment {
        merged.page_alignment = edited.page_alignment;
    }
    if edited.margins_mm.left_mm != base.margins_mm.left_mm {
        merged.margins_mm.left_mm = edited.margins_mm.left_mm;
    }
    if edited.margins_mm.top_mm != base.margins_mm.top_mm {
        merged.margins_mm.top_mm = edited.margins_mm.top_mm;
    }
    if edited.margins_mm.right_mm != base.margins_mm.right_mm {
        merged.margins_mm.right_mm = edited.margins_mm.right_mm;
    }
    if edited.margins_mm.bottom_mm != base.margins_mm.bottom_mm {
        merged.margins_mm.bottom_mm = edited.margins_mm.bottom_mm;
    }
    if edited.despeckle_level != base.despeckle_level {
        merged.despeckle_level = edited.despeckle_level;
    }
    if edited.auto_dewarp != base.auto_dewarp {
        merged.auto_dewarp = edited.auto_dewarp;
    }
    if edited.auto_dewarp_depth != base.auto_dewarp_depth {
        merged.auto_dewarp_depth = edited.auto_dewarp_depth;
    }
    if edited.reading_order != base.reading_order {
        merged.reading_order = edited.reading_order;
    }
    if edited.skip_blank_pages != base.skip_blank_pages {
        merged.skip_blank_pages = edited.skip_blank_pages;
    }
    if edited.page_override_defaults != base.page_override_defaults {
        merged.page_override_defaults = merge_page_override(
            &merged.page_override_defaults,
            &edited.page_override_defaults,
        );
    }
    for (&page, edited_page) in &edited.page_overrides {
        let target = merge_page_override(&merged.page(page), edited_page);
        merged.set_page(page, target);
    }
    merged
}

fn merge_page_override(loaded: &PageOverride, edited_page: &PageOverride) -> PageOverride {
    let mut target = loaded.clone();
    if edited_page.rotation_degrees != 0 {
        target.rotate_to(edited_page.rotation_degrees);
    }
    if edited_page.layout_override != PageLayout::Auto {
        target.layout_override = edited_page.layout_override;
    }
    if edited_page.excluded {
        target.excluded = true;
    }
    if let Some(split) = edited_page.manual_split {
        target.manual_split = Some(split);
    }
    if let Some(skew) = edited_page.manual_skew_degrees {
        target.manual_skew_degrees = Some(skew);
    }
    if let Some(output) = edited_page.output_mode_override {
        target.output_mode_override = Some(output);
    }
    for half in [Half::Full, Half::Left, Half::Right] {
        if let Some(box_rect) = edited_page.manual_content_boxes.get(half).copied() {
            target.manual_content_boxes.set(half, Some(box_rect));
        }
        if let Some(alignment) = edited_page.placement_overrides.get(half).copied() {
            target.placement_overrides.set(half, Some(alignment));
        }
    }
    if !edited_page.manual_zones.is_empty() {
        target.manual_zones = edited_page.manual_zones.clone();
    }
    if let Some(page_margins) = edited_page.margins_mm {
        target.margins_mm = Some(page_margins);
    }
    target
}

/// Only the document-wide preference fields changed by an edit, merged over what is stored on disk
/// so untouched preferences from another open document are never overwritten.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeneralPatch {
    pub preserve_original_quality: Option<bool>,
    pub binarization: Option<Binarization>,
    pub normalize_illumination: Option<bool>,
    pub reading_order: Option<ReadingOrder>,
    pub thickness: Option<i8>,
    pub crop: Option<bool>,
    pub match_page_size: Option<bool>,
    pub page_alignment: Option<Alignment>,
    pub despeckle_level: Option<Despeckle>,
    pub auto_dewarp: Option<bool>,
    pub auto_dewarp_depth: Option<Option<f64>>,
    pub skip_blank_pages: Option<bool>,
}

impl GeneralPatch {
    pub fn diff(before: &Options, after: &Options) -> Self {
        Self {
            preserve_original_quality: (before.preserve_original_quality
                != after.preserve_original_quality)
                .then_some(after.preserve_original_quality),
            binarization: (before.binarization != after.binarization).then_some(after.binarization),
            normalize_illumination: (before.normalize_illumination != after.normalize_illumination)
                .then_some(after.normalize_illumination),
            reading_order: (before.reading_order != after.reading_order)
                .then_some(after.reading_order),
            thickness: (before.thickness != after.thickness).then_some(after.thickness),
            crop: (before.crop != after.crop).then_some(after.crop),
            match_page_size: (before.match_page_size != after.match_page_size)
                .then_some(after.match_page_size),
            page_alignment: (before.page_alignment != after.page_alignment)
                .then_some(after.page_alignment),
            despeckle_level: (before.despeckle_level != after.despeckle_level)
                .then_some(after.despeckle_level),
            auto_dewarp: (before.auto_dewarp != after.auto_dewarp).then_some(after.auto_dewarp),
            auto_dewarp_depth: (before.auto_dewarp_depth != after.auto_dewarp_depth)
                .then_some(after.auto_dewarp_depth),
            skip_blank_pages: (before.skip_blank_pages != after.skip_blank_pages)
                .then_some(after.skip_blank_pages),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn merge_from(&mut self, newer: &Self) {
        if let Some(v) = newer.preserve_original_quality {
            self.preserve_original_quality = Some(v);
        }
        if let Some(v) = newer.binarization {
            self.binarization = Some(v);
        }
        if let Some(v) = newer.normalize_illumination {
            self.normalize_illumination = Some(v);
        }
        if let Some(v) = newer.reading_order {
            self.reading_order = Some(v);
        }
        if let Some(v) = newer.thickness {
            self.thickness = Some(v);
        }
        if let Some(v) = newer.crop {
            self.crop = Some(v);
        }
        if let Some(v) = newer.match_page_size {
            self.match_page_size = Some(v);
        }
        if let Some(v) = newer.page_alignment {
            self.page_alignment = Some(v);
        }
        if let Some(v) = newer.despeckle_level {
            self.despeckle_level = Some(v);
        }
        if let Some(v) = newer.auto_dewarp {
            self.auto_dewarp = Some(v);
        }
        if let Some(v) = newer.auto_dewarp_depth {
            self.auto_dewarp_depth = Some(v);
        }
        if let Some(v) = newer.skip_blank_pages {
            self.skip_blank_pages = Some(v);
        }
    }
}

impl Saved {
    /// Records `options`' document-wide preferences for every document. Per-document choices
    /// (page overrides, layout mode, output mode, margins) are never persisted.
    #[cfg(test)]
    pub fn record(&mut self, options: &Options) {
        self.apply_patch(&GeneralPatch::diff(&self.preferences, options));
    }

    /// Applies only the changed general preference fields in `patch` over the stored preferences.
    pub fn apply_patch(&mut self, patch: &GeneralPatch) {
        if let Some(v) = patch.preserve_original_quality {
            self.preferences.preserve_original_quality = v;
        }
        if let Some(v) = patch.binarization {
            self.preferences.binarization = v;
        }
        if let Some(v) = patch.normalize_illumination {
            self.preferences.normalize_illumination = v;
        }
        if let Some(v) = patch.reading_order {
            self.preferences.reading_order = v;
        }
        if let Some(v) = patch.thickness {
            self.preferences.thickness = v;
        }
        if let Some(v) = patch.crop {
            self.preferences.crop = v;
        }
        if let Some(v) = patch.match_page_size {
            self.preferences.match_page_size = v;
        }
        if let Some(v) = patch.page_alignment {
            self.preferences.page_alignment = v;
        }
        if let Some(v) = patch.despeckle_level {
            self.preferences.despeckle_level = v;
        }
        if let Some(v) = patch.auto_dewarp {
            self.preferences.auto_dewarp = v;
        }
        if let Some(v) = patch.auto_dewarp_depth {
            self.preferences.auto_dewarp_depth = v;
        }
        if let Some(v) = patch.skip_blank_pages {
            self.preferences.skip_blank_pages = v;
        }
    }

    fn file(&self) -> File<'_> {
        File {
            schema_version: SCHEMA,
            settings: Settings {
                known: preferences_value(&self.preferences),
                other: &self.other_settings,
            },
            other: &self.other_blocks,
        }
    }
}

/// Writes the file in one replacement.
pub fn save(profile: &Path, saved: &Saved) -> std::io::Result<()> {
    let mut saved = saved.clone();
    let documents = saved.other_blocks.get(DOCUMENTS);
    if !documents.is_some_and(|block| block.get().starts_with('{')) {
        let empty = RawValue::from_string("{}".to_owned())?;
        saved.other_blocks.insert(DOCUMENTS.to_owned(), empty);
    }
    let mut bytes = serde_json::to_vec_pretty(&saved.file())?;
    bytes.push(b'\n');
    fsio::write_atomic(&path(profile), &bytes)
}

/// Reads, records and writes `options`' general preferences in one step.
#[cfg(test)]
pub fn update(profile: &Path, options: &Options, now_ms: f64) -> std::io::Result<()> {
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = load(profile, now_ms)?;
    saved.record(options);
    save(profile, &saved)
}

/// Reads the current profile file, overlays only the changed fields in `patch`, and saves.
pub fn update_patch(profile: &Path, patch: &GeneralPatch, now_ms: f64) -> std::io::Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = load(profile, now_ms)?;
    saved.apply_patch(patch);
    save(profile, &saved)
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::settings::{LayoutMode, OutputMode, PageLayout, Rect, Split};

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("evb-scan-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn general_preferences_persist_and_per_document_choices_never_do() {
        let dir = scratch("round-trip");
        let mut options = Options {
            binarization: Binarization::Wolf,
            layout_mode: LayoutMode::ForceTwoPage,
            output_mode: OutputMode::Grayscale,
            margins_mm: Margins::all(9.0),
            ..Default::default()
        };
        options.edit_page(1, |page| {
            page.manual_split = Some(Split {
                x_normalized: 0.494,
                rotation_degrees: 0,
            });
            page.rotate_to(90);
            page.layout_override = PageLayout::Spread;
            page.manual_content_boxes.full = Some(Rect {
                rotation_degrees: 90,
                x_normalized: 0.1,
                y_normalized: 0.1,
                width_normalized: 0.5,
                height_normalized: 0.6,
            });
        });
        update(&dir, &options, 1_000.0).unwrap();
        let saved = load(&dir, 2_000.0).unwrap();
        assert_eq!(saved.preferences.binarization, Binarization::Wolf);
        assert_eq!(saved.preferences.layout_mode, LayoutMode::Auto);
        assert_eq!(saved.preferences.output_mode, OutputMode::Auto);
        assert_eq!(saved.preferences.margins_mm, Margins::default());
        assert!(saved.preferences.page_overrides.is_empty());
        assert!(saved.preferences.page_override_defaults.is_default());

        let raw: Value = serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert_eq!(raw["documentOverrides"], json!({}));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_document_block_the_old_app_refuses_becomes_an_empty_one() {
        let dir = scratch("no-object");
        for block in ["null", "[1]", "7"] {
            let text =
                format!(r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{block}}}"#);
            std::fs::write(path(&dir), text).unwrap();
            let patch = GeneralPatch {
                crop: Some(false),
                ..Default::default()
            };
            update_patch(&dir, &patch, 1.0).unwrap();
            let raw: Value = serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
            assert_eq!(raw["documentOverrides"], json!({}));
            assert_eq!(raw["settings"]["crop"], false);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_bad_file_is_moved_aside_and_defaults_are_used() {
        let dir = scratch("corrupt");
        std::fs::write(path(&dir), b"{ not json").unwrap();
        assert_eq!(load(&dir, 7.0).unwrap().preferences, Options::default());
        assert!(!path(&dir).exists());
        assert!(dir.join(format!("{FILE_NAME}.7.corrupt")).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_error_other_than_missing_fails_load_and_refuses_to_overwrite() {
        let dir = scratch("read-error");
        let file = path(&dir);
        // A directory at the settings path triggers a non-missing read error on every OS.
        std::fs::create_dir(&file).unwrap();
        let err = load(&dir, 1_000.0).unwrap_err();
        assert!(!fsio::is_missing(&err));
        let options = Options {
            binarization: Binarization::Wolf,
            ..Default::default()
        };
        assert!(update(&dir, &options, 2_000.0).is_err());
        assert!(file.is_dir(), "unreadable path must remain untouched");
        std::fs::remove_dir(&file).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let initial = Options {
                binarization: Binarization::Sauvola,
                ..Default::default()
            };
            update(&dir, &initial, 1_000.0).unwrap();
            let before = std::fs::read(&file).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            let readable_as_root = std::fs::read(&file).is_ok();
            if !readable_as_root {
                assert!(load(&dir, 2_000.0).is_err());
                assert!(update(&dir, &options, 2_000.0).is_err());
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    before,
                    "a read failure must not drop saved preferences"
                );
            } else {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merge_edits_keeps_loaded_choices_and_applies_preload_edits() {
        let loaded = Options {
            binarization: Binarization::Wolf,
            margins_mm: Margins::all(8.0),
            ..Default::default()
        };
        let mut edited = Options {
            crop: false,
            ..Default::default()
        };
        edited.edit_page(2, |page| page.excluded = true);
        edited.edit_page(3, |page| {
            page.output_mode_override = Some(OutputMode::Color)
        });

        let merged = merge_edits(&loaded, &edited);
        assert_eq!(merged.binarization, Binarization::Wolf);
        assert_eq!(merged.margins_mm, Margins::all(8.0));
        assert!(!merged.crop);
        assert!(merged.page(2).excluded);
        assert_eq!(merged.page(3).output_mode_override, Some(OutputMode::Color));
    }

    /// An older file with `documentOverrides` (schema 1 or 2) still loads its general
    /// preferences and does not use `documentOverrides`.
    #[test]
    fn legacy_file_with_document_overrides_loads_its_general_preferences() {
        let dir = scratch("legacy-overrides");
        let file = json!({
            "schemaVersion": 1,
            "settings": {"pageAlignment": "top-center", "marginMm": 7, "despeckle": false,
                "binarization": "sauvola", "thickness": 9},
            "documentOverrides": {
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa": {
                    "lastUsedAtMs": 5,
                    "layoutMode": "force-single",
                    "overrides": {
                        "1": {"manualSplit": {"xNormalized": 0.494, "rotationDegrees": 0}}
                    }
                }
            },
        });
        std::fs::write(path(&dir), serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        let saved = load(&dir, 10.0).unwrap();
        let p = &saved.preferences;
        assert_eq!(p.page_alignment, Alignment::Ink);
        assert_eq!(p.margins_mm, Margins::all(7.0));
        assert_eq!(p.despeckle_level, Despeckle::Off);
        assert_eq!(p.binarization, Binarization::Sauvola);
        assert_eq!(p.thickness, 5);
        assert_eq!(p.layout_mode, LayoutMode::Auto);
        assert!(p.page_overrides.is_empty());

        let mut next = p.clone();
        next.binarization = Binarization::Wolf;
        update(&dir, &next, 20.0).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert_eq!(written["schemaVersion"], 2);
        assert_eq!(written["settings"]["binarization"], "wolf");
        assert_eq!(written["settings"]["marginsMm"]["leftMm"], 7.0);
        assert_eq!(written["settings"]["despeckleLevel"], "off");
        assert!(written["settings"].get("marginMm").is_none());
        assert!(written["settings"].get("despeckle").is_none());
        assert_eq!(written["documentOverrides"], file["documentOverrides"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_choice_keeps_every_unknown_block_byte_for_byte() {
        let dir = scratch("unknown-blocks");
        // Key order, spacing and number spelling that a decode and encode would not keep.
        let overrides = r#"{"b0": {"lastUsedAtMs": 5.0,
   "overrides": {"2":{"excluded":true}, "1":{"manualSkewDegrees":1.50}}}, "a0":{ }}"#;
        let future = r#"[ 1e2, {"z":1,"a":"\u00e9"} ]"#;
        let setting = r#"{"y":1.0,  "x":2}"#;
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"documentOverrides": {overrides}, "schemaVersion": 2, "future": {future},
"settings": {{"binarization": "sauvola", "autoDewarpDepth": 2, "futureSetting": {setting}}}}}"#
            ),
        )
        .unwrap();
        for (method, name) in [(Binarization::Wolf, "wolf"), (Binarization::Otsu, "otsu")] {
            let patch = GeneralPatch {
                binarization: Some(method),
                auto_dewarp_depth: Some(None),
                ..Default::default()
            };
            update_patch(&dir, &patch, 20.0).unwrap();
            let text = std::fs::read_to_string(path(&dir)).unwrap();
            let blocks: BTreeMap<String, Box<RawValue>> = serde_json::from_str(&text).unwrap();
            assert_eq!(blocks["documentOverrides"].get(), overrides);
            assert_eq!(blocks["future"].get(), future);
            let settings: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(blocks["settings"].get()).unwrap();
            assert_eq!(settings["futureSetting"].get(), setting);
            assert_eq!(settings["binarization"].get(), format!("\"{name}\""));
            assert!(!settings.contains_key("autoDewarpDepth"));
            assert_eq!(text.matches("\"binarization\"").count(), 1);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
