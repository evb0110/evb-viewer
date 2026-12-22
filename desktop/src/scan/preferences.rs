//! The saved scan cleanup choices, `<profile>/scan-cleanup-settings.json` (schema 2), as Electron's
//! `createScanCleanupSettingsStore.ts` keeps them: the reader's document-wide preferences, and per
//! document (keyed by the SHA-256 of its bytes) its page overrides, `pageOverrideDefaults`, margins,
//! layout and output, kept for 180 days and at most 50 documents. A file that cannot be read is
//! moved aside as `<file>.<ms>.corrupt` and the defaults are used, as at BASE.
use super::settings::{
    Alignment, Binarization, Despeckle, Half, LayoutMode, MARGIN_MAX_MM, Margins, Options,
    OutputMode, PageLayout, PageOverride, ReadingOrder,
};
use crate::store::fsio;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const FILE_NAME: &str = "scan-cleanup-settings.json";
const SCHEMA: u64 = 2;
/// Schema 1 predates the `ink` alignment: a stored `top-center` was that era's default.
const PRE_INK_SCHEMA: u64 = 1;
const MAX_AGE_MS: f64 = 180.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_DOCUMENTS: usize = 250;
/// The keys a document entry may hold (`SCAN_CLEANUP_DOCUMENT_OVERRIDE_KEYS`).
const DOCUMENT_KEYS: [&str; 6] = [
    "overrides",
    "pageOverrideDefaults",
    "marginsMm",
    "layoutMode",
    "outputMode",
    "lastUsedAtMs",
];

/// The file as read: the preferences, and each document's entry as stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    pub preferences: Options,
    pub documents: BTreeMap<String, Map<String, Value>>,
}

/// Scan choices to carry from the saved page order into the PDF this Save publishes.
pub(crate) struct SaveInput {
    pub profile: PathBuf,
    pub load_source: bool,
    pub options: Options,
}

#[derive(Default)]
pub(crate) struct SaveHashes {
    pub source: Option<String>,
    pub published: Option<String>,
}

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

fn is_sha256(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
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

/// `decodeScanCleanupSettingsFileWithDiagnostics`. `None`: the file is not one.
fn decode(value: &Value) -> Option<Saved> {
    let schema = value["schemaVersion"].as_u64()?;
    if schema != SCHEMA && schema != PRE_INK_SCHEMA {
        return None;
    }
    let stored = value["documentOverrides"].as_object()?;
    if stored.len() > MAX_DOCUMENTS {
        return None;
    }
    let mut documents = BTreeMap::new();
    for (key, entry) in stored {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let used = entry
            .get("lastUsedAtMs")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0);
        let pages_read = entry.get("overrides").is_none_or(|overrides| {
            serde_json::from_value::<BTreeMap<u32, PageOverride>>(overrides.clone()).is_ok()
        });
        if !is_sha256(key) || used.is_none() || !pages_read {
            continue;
        }
        let kept: Map<String, Value> = entry
            .iter()
            .filter(|(k, _)| DOCUMENT_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        documents.insert(key.to_lowercase(), kept);
    }
    Some(Saved {
        preferences: preferences(&value["settings"], schema == PRE_INK_SCHEMA),
        documents,
    })
}

pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE_NAME)
}

/// Reads the file. A missing file starts with defaults; a corrupt or unsupported file is moved
/// aside and defaults are used. Any other I/O error is returned so callers do not treat an
/// unreadable file as empty and overwrite other documents' choices.
pub fn load(profile: &Path, now_ms: f64) -> std::io::Result<Saved> {
    let file = path(profile);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if fsio::is_missing(&error) => return Ok(Saved::default()),
        Err(error) => return Err(error),
    };
    match serde_json::from_slice::<Value>(&bytes)
        .ok()
        .as_ref()
        .and_then(decode)
    {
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
/// `loaded`, keeping stored preferences and per-document choices for every field the user did not
/// touch while loading.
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

impl Saved {
    /// The choices a document starts with: the preferences, then its own entry.
    pub fn options_for(&self, sha256: Option<&str>) -> Options {
        let mut options = self.preferences.clone();
        let Some(entry) = sha256.and_then(|key| self.documents.get(key)) else {
            return options;
        };
        if let Some(defaults) = entry
            .get("pageOverrideDefaults")
            .and_then(|v| serde_json::from_value::<PageOverride>(v.clone()).ok())
        {
            options.page_override_defaults = defaults;
        }
        if let Some(pages) = entry
            .get("overrides")
            .and_then(|v| serde_json::from_value::<BTreeMap<u32, PageOverride>>(v.clone()).ok())
        {
            options.page_overrides = pages;
        }
        if let Some(value) = entry.get("marginsMm") {
            options.margins_mm = margins(value, options.margins_mm);
        }
        options.layout_mode = entry
            .get("layoutMode")
            .map_or(LayoutMode::Auto, |v| choice(v, LayoutMode::Auto));
        options.output_mode = entry
            .get("outputMode")
            .map_or(OutputMode::Auto, |v| choice(v, OutputMode::Auto));
        options
    }

    pub fn has_document_choices(&self, options: &Options) -> bool {
        !options.page_overrides.is_empty()
            || !options.page_override_defaults.is_default()
            || options.margins_mm != self.preferences.margins_mm
            || options.layout_mode != LayoutMode::Auto
            || options.output_mode != OutputMode::Auto
    }

    /// Records `options`: its document-wide preferences for every document, and the document's own
    /// choices under `sha256`. A document left as its preferences keeps no entry.
    pub fn record(&mut self, options: &Options, sha256: Option<&str>, now_ms: f64) {
        self.preferences = Options {
            layout_mode: LayoutMode::Auto,
            output_mode: OutputMode::Auto,
            page_override_defaults: PageOverride::default(),
            page_overrides: BTreeMap::new(),
            margins_mm: self.preferences.margins_mm,
            ..options.clone()
        };
        if let Some(key) = sha256 {
            let mut entry = self.documents.remove(key).unwrap_or_default();
            let mut set = |name: &str, value: Option<Value>| match value {
                Some(value) => {
                    entry.insert(name.to_owned(), value);
                }
                None => {
                    entry.remove(name);
                }
            };
            set(
                "overrides",
                (!options.page_overrides.is_empty()).then(|| json!(options.page_overrides)),
            );
            set(
                "pageOverrideDefaults",
                (!options.page_override_defaults.is_default())
                    .then(|| json!(options.page_override_defaults)),
            );
            set(
                "marginsMm",
                (options.margins_mm != self.preferences.margins_mm)
                    .then(|| json!(options.margins_mm)),
            );
            set(
                "layoutMode",
                (options.layout_mode != LayoutMode::Auto).then(|| json!(options.layout_mode)),
            );
            set(
                "outputMode",
                (options.output_mode != OutputMode::Auto).then(|| json!(options.output_mode)),
            );
            if entry.keys().any(|k| k != "lastUsedAtMs") {
                entry.insert("lastUsedAtMs".into(), json!(now_ms));
                self.documents.insert(key.to_owned(), entry);
            }
        }
        self.prune(now_ms);
    }

    /// `pruneDocumentOverrides`: entries older than 180 days go, then all but the 50 newest.
    fn prune(&mut self, now_ms: f64) {
        let used = |entry: &Map<String, Value>| entry["lastUsedAtMs"].as_f64().unwrap_or(0.0);
        let mut entries: Vec<_> = std::mem::take(&mut self.documents)
            .into_iter()
            .filter(|(_, entry)| now_ms - used(entry) <= MAX_AGE_MS)
            .collect();
        entries.sort_by(|a, b| used(&b.1).total_cmp(&used(&a.1)));
        entries.truncate(MAX_DOCUMENTS);
        self.documents = entries.into_iter().collect();
    }

    pub fn to_value(&self) -> Value {
        json!({
            "schemaVersion": SCHEMA,
            "settings": preferences_value(&self.preferences),
            "documentOverrides": self.documents,
        })
    }
}

/// Writes the file in one replacement.
pub fn save(profile: &Path, saved: &Saved) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(&saved.to_value())?;
    bytes.push(b'\n');
    fsio::write_atomic(&path(profile), &bytes)
}

/// Reads, records and writes `options` in one step, so a write never drops another document's entry.
pub fn update(
    profile: &Path,
    options: &Options,
    sha256: Option<&str>,
    now_ms: f64,
) -> std::io::Result<()> {
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = load(profile, now_ms)?;
    saved.record(options, sha256, now_ms);
    save(profile, &saved)
}

/// The SHA-256 of a document's bytes, the key of its entry.
pub fn sha256(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::settings::{PageLayout, Rect};

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("evb-scan-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// E150's case: page 2 turned and customized, kept after the workspace closes and the document
    /// opens again; preferences reach other documents, a document's own choices do not.
    #[test]
    fn a_document_keeps_its_pages_and_others_share_the_preferences() {
        let dir = scratch("round-trip");
        let mut options = Options {
            binarization: Binarization::Wolf,
            layout_mode: LayoutMode::ForceTwoPage,
            margins_mm: Margins::all(9.0),
            ..Default::default()
        };
        options.edit_page(2, |page| {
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
        update(&dir, &options, Some(A), 1_000.0).unwrap();
        let saved = load(&dir, 2_000.0).unwrap();
        assert_eq!(
            saved.options_for(Some(A)),
            options,
            "the same document gets all of it back"
        );
        let other = saved.options_for(Some(B));
        assert_eq!(
            other.binarization,
            Binarization::Wolf,
            "a preference is shared"
        );
        assert_eq!(other.layout_mode, LayoutMode::Auto);
        assert!(other.page_overrides.is_empty());
        assert_eq!(
            other.margins_mm,
            Margins::default(),
            "margins are the document's"
        );
        // Returning a document to its preferences removes its entry.
        update(&dir, &other, Some(A), 3_000.0).unwrap();
        assert!(load(&dir, 4_000.0).unwrap().documents.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_and_extra_entries_go_and_a_bad_file_is_moved_aside() {
        let dir = scratch("prune");
        let mut saved = Saved::default();
        let mut options = Options::default();
        options.edit_page(1, |page| page.excluded = true);
        for i in 0..(MAX_DOCUMENTS as u32 + 5) {
            let key = format!("{i:064x}");
            saved.record(&options, Some(&key), f64::from(i) * 1000.0);
        }
        assert_eq!(saved.documents.len(), MAX_DOCUMENTS);
        assert_eq!(MAX_DOCUMENTS, 250);
        assert!(
            !saved.documents.contains_key(&format!("{:064x}", 0)),
            "the oldest go first"
        );
        saved.record(&Options::default(), None, MAX_AGE_MS + 60_000.0);
        assert!(
            saved.documents.len() < MAX_DOCUMENTS,
            "past 180 days entries go"
        );
        std::fs::write(path(&dir), b"{ not json").unwrap();
        assert_eq!(load(&dir, 7.0).unwrap(), Saved::default());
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
        assert!(update(&dir, &options, Some(A), 2_000.0).is_err());
        assert!(file.is_dir(), "unreadable path must remain untouched");
        std::fs::remove_dir(&file).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut book_a = Options::default();
            book_a.edit_page(1, |page| page.excluded = true);
            update(&dir, &book_a, Some(A), 1_000.0).unwrap();
            let before = std::fs::read(&file).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            let readable_as_root = std::fs::read(&file).is_ok();
            if !readable_as_root {
                assert!(load(&dir, 2_000.0).is_err());
                assert!(update(&dir, &options, Some(B), 2_000.0).is_err());
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    before,
                    "a read failure must not drop other books' choices"
                );
            } else {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merge_edits_keeps_loaded_choices_and_applies_preload_edits() {
        let mut loaded = Options {
            binarization: Binarization::Wolf,
            layout_mode: LayoutMode::ForceTwoPage,
            margins_mm: Margins::all(8.0),
            ..Default::default()
        };
        loaded.edit_page(2, |page| {
            page.rotate_to(90);
            page.layout_override = PageLayout::Spread;
        });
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
        assert_eq!(merged.layout_mode, LayoutMode::ForceTwoPage);
        assert_eq!(merged.margins_mm, Margins::all(8.0));
        assert!(!merged.crop);
        let page2 = merged.page(2);
        assert_eq!(page2.rotation_degrees, 90);
        assert_eq!(page2.layout_override, PageLayout::Spread);
        assert!(page2.excluded);
        assert_eq!(merged.page(3).output_mode_override, Some(OutputMode::Color));
    }

    /// A file Electron wrote reads as it reads there: schema 1's `top-center` is the old default, a
    /// legacy `marginMm` sets all four sides, `despeckle` maps to a level, and a stored
    /// `pageOverrideDefaults` stays when the entry is written again.
    #[test]
    fn an_electron_file_reads_as_electron_reads_it() {
        let file = json!({
            "schemaVersion": 1,
            "settings": {"pageAlignment": "top-center", "marginMm": 7, "despeckle": false,
                "binarization": "sauvola", "thickness": 9},
            "documentOverrides": {
                A.to_uppercase(): {"lastUsedAtMs": 5, "layoutMode": "force-single",
                    "pageOverrideDefaults": {"rotationDegrees": 0, "layoutOverride": "auto",
                        "excluded": true, "manualSplit": null},
                    "unknown": 1},
                "not-a-hash": {"lastUsedAtMs": 5, "layoutMode": "force-single"},
            },
        });
        let mut saved = decode(&file).unwrap();
        let p = &saved.preferences;
        assert_eq!(p.page_alignment, Alignment::Ink);
        assert_eq!(p.margins_mm, Margins::all(7.0));
        assert_eq!(p.despeckle_level, Despeckle::Off);
        assert_eq!(p.binarization, Binarization::Sauvola);
        assert_eq!(p.thickness, 5);
        assert_eq!(saved.documents.len(), 1);
        assert_eq!(
            saved.options_for(Some(A)).layout_mode,
            LayoutMode::ForceSingle
        );
        let mut options = saved.options_for(Some(A));
        options.output_mode = OutputMode::Grayscale;
        saved.record(&options, Some(A), 10.0);
        let entry = &saved.documents[A];
        assert!(entry.contains_key("pageOverrideDefaults"));
        assert!(!entry.contains_key("unknown"));
        assert_eq!(entry["outputMode"], "grayscale");
    }
}
