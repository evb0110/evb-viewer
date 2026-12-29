//! One-time read-only import of Stable (`EVB Viewer`) user preferences into Next (`EVB Viewer Next`).
//!
//! Hard rules (D29):
//! - Stable's profile is only read, never written, locked, quarantined or migrated.
//! - Symlinks in Stable's profile are never followed.
//! - If a Stable file changes while being read, that part is skipped and retried next start.
//! - A per-part marker (`stable-import.json`) in Next's profile records each part independently:
//!   missing, newer-schema or damaged parts count as `done` (never retried); transient read/write
//!   errors or concurrent changes count as `retry` up to 3 attempts total.
//! - Values the user has already changed in Next always win.
//! - Fast JSON parts run synchronously before `Settings::load` / `Recent::load`; verified OCR model
//!   copies run on a background thread so startup is never slowed down.

use crate::{
    assistant::{consent, providers::store::accent},
    bounded_json,
    ocr::registry,
    scan,
    shell::{
        catalog::LANGUAGES,
        settings::{
            ASSISTANT_WIDTH_DEFAULT, ASSISTANT_WIDTH_MAX, ASSISTANT_WIDTH_MIN, AnnotationStyles,
            DEFAULT_ANNOTATION_COLOR, PenPressure, PerformanceMode, SIDEBAR_WIDTH_DEFAULT,
            SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, STROKE_WIDTH_MAX, STROKE_WIDTH_MIN,
            TEXT_SIZE_MAX, TEXT_SIZE_MIN, TabMemoryPolicy, ViewMode, ZOOMS, clamp_panel_width,
            normalize_hex_color_opt, os_username,
        },
    },
    store::{fsio, guard, installed, witness},
    workspace::recent,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MARKER_FILE: &str = "stable-import.json";
const MARKER_VERSION: u32 = 1;
const MAX_ATTEMPTS: u32 = 3;
const MAX_JSON_BYTES: u64 = 4 << 20;
const MAX_AUTHOR_NAME_LENGTH: usize = 256;
const COPY_CHUNK_BYTES: usize = 256 * 1024;
/// Minimum free disk space to leave behind when copying OCR models into Next's profile.
pub const OCR_FREE_HEADROOM_BYTES: u64 = 512 << 20;

const SCALES: &[&str] = &["auto", "compact", "default", "comfortable", "large"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    Settings,
    RecentFiles,
    AssistantProviders,
    ScanCleanup,
    OcrModels,
}

impl Part {
    pub const ALL: [Self; 5] = [
        Self::Settings,
        Self::RecentFiles,
        Self::AssistantProviders,
        Self::ScanCleanup,
        Self::OcrModels,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartStatus {
    /// Completed (copied, unchanged, missing, unsupported/newer, damaged, or reached max attempts).
    Done,
    /// Failed due to a transient read/write/concurrent-change error; retry next start while attempts < 3.
    Retry,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartRecord {
    pub status: PartStatus,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub copied: bool,
}

impl PartRecord {
    fn is_finished(&self) -> bool {
        self.status == PartStatus::Done || self.attempts >= MAX_ATTEMPTS
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    pub version: u32,
    pub updated_at_ms: i64,
    pub parts: BTreeMap<Part, PartRecord>,
}

impl Marker {
    fn new() -> Self {
        Self {
            version: MARKER_VERSION,
            updated_at_ms: now_ms(),
            parts: BTreeMap::new(),
        }
    }

    fn part_finished(&self, part: Part) -> bool {
        self.parts.get(&part).is_some_and(PartRecord::is_finished)
    }

    fn all_finished(&self) -> bool {
        Part::ALL.iter().all(|part| self.part_finished(*part))
    }

    fn record_done(&mut self, part: Part, copied: bool) {
        let attempts = self
            .parts
            .get(&part)
            .map_or(0, |record| record.attempts)
            .saturating_add(1);
        let prev_copied = self.parts.get(&part).is_some_and(|record| record.copied);
        self.parts.insert(
            part,
            PartRecord {
                status: PartStatus::Done,
                attempts,
                copied: prev_copied || copied,
            },
        );
        self.updated_at_ms = now_ms();
    }

    fn record_retry(&mut self, part: Part, copied: bool) {
        let attempts = self
            .parts
            .get(&part)
            .map_or(0, |record| record.attempts)
            .saturating_add(1);
        let prev_copied = self.parts.get(&part).is_some_and(|record| record.copied);
        let status = if attempts >= MAX_ATTEMPTS {
            PartStatus::Done
        } else {
            PartStatus::Retry
        };
        self.parts.insert(
            part,
            PartRecord {
                status,
                attempts,
                copied: prev_copied || copied,
            },
        );
        self.updated_at_ms = now_ms();
    }
}

/// Result of the synchronous startup pass (settings, recent files, scan cleanup, assistant accounts).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    /// Categories copied during this startup's synchronous pass.
    pub copied: Vec<Part>,
    /// True when OCR models remain to be checked/copied on a background thread.
    pub ocr_pending: bool,
    /// Stable profile directory to hand to the background OCR pass when `ocr_pending` is true.
    pub stable_dir: Option<PathBuf>,
}

/// Final summary of what this launch actually copied (sync + background OCR combined).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub copied: Vec<Part>,
}

impl ImportSummary {
    pub fn is_empty(&self) -> bool {
        self.copied.is_empty()
    }
}

/// Formats the single user-facing startup toast title and description, naming only the
/// categories that were really copied. Returns `None` when nothing was copied.
pub fn format_summary(
    summary: &ImportSummary,
    strings: &crate::shell::catalog::Strings,
) -> Option<(String, String)> {
    if summary.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    let mut labels = Vec::new();
    for &part in &summary.copied {
        if !seen.insert(part) {
            continue;
        }
        let key = match part {
            Part::Settings => "stableImport.partSettings",
            Part::RecentFiles => "stableImport.partRecentFiles",
            Part::ScanCleanup => "stableImport.partScanCleanup",
            Part::AssistantProviders => "stableImport.partAssistantProviders",
            Part::OcrModels => "stableImport.partOcrModels",
        };
        labels.push(strings.text(key));
    }
    if labels.is_empty() {
        return None;
    }
    let title = strings.text("stableImport.title").to_owned();
    let description = strings
        .text("stableImport.description")
        .replace("{items}", &labels.join(", "));
    Some((title, description))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepResult {
    /// Finished cleanly (copied = true if any data was written to Next).
    Done { copied: bool },
    /// Transient read/write error or Stable file changed mid-read; retry next start (up to 3x).
    Retry { copied: bool },
    /// One of the two files is not one this version can read, so nothing was copied.
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn from_meta(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

enum ReadStable {
    Missing,
    /// Symlink, directory, special file or exceeds byte cap: terminal (not retried).
    Unsupported,
    /// File changed while reading or transient I/O error: retryable.
    Retry,
    Ok(Vec<u8>),
}

/// Reads a regular Stable file without following symlinks and detects concurrent modification.
fn read_stable_file(path: &Path, max_bytes: u64) -> ReadStable {
    let before = match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() > max_bytes {
                return ReadStable::Unsupported;
            }
            FileStamp::from_meta(&meta)
        }
        Err(error) if fsio::is_missing(&error) => return ReadStable::Missing,
        Err(_) => return ReadStable::Retry,
    };
    let mut bytes = Vec::with_capacity(before.len.min(max_bytes) as usize);
    let read_result = File::open(path).and_then(|file| {
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
    });
    if read_result.is_err() {
        return ReadStable::Retry;
    }
    if bytes.len() as u64 > max_bytes {
        return ReadStable::Retry;
    }
    let after = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => FileStamp::from_meta(&meta),
        _ => return ReadStable::Retry,
    };
    if after != before || bytes.len() as u64 != after.len {
        return ReadStable::Retry;
    }
    ReadStable::Ok(bytes)
}

enum ReadNextJson {
    Missing,
    Corrupt,
    IoError,
    Ok(Value),
}

fn read_next_json(path: &Path) -> ReadNextJson {
    let meta = match crate::store::replace::read_recovered(path, || fs::symlink_metadata(path)) {
        Ok(Some(meta)) => meta,
        Ok(None) => return ReadNextJson::Missing,
        Err(_) => return ReadNextJson::IoError,
    };
    if !meta.is_file() || meta.len() > MAX_JSON_BYTES {
        return ReadNextJson::Corrupt;
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return ReadNextJson::IoError,
    };
    match bounded_json::from_slice::<Value>(&bytes) {
        Ok(value) if value.is_object() => ReadNextJson::Ok(value),
        _ => ReadNextJson::Corrupt,
    }
}

enum MarkerLoad {
    Ready(Marker),
    Unsupported,
}

fn load_marker(next_dir: &Path) -> io::Result<MarkerLoad> {
    let path = next_dir.join(MARKER_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                && let Some(obj) = value.as_object()
                && obj
                    .get("version")
                    .is_some_and(|v| v.as_u64() != Some(u64::from(MARKER_VERSION)))
            {
                return Ok(MarkerLoad::Unsupported);
            }
            match serde_json::from_slice::<Marker>(&bytes) {
                Ok(marker) if marker.version == MARKER_VERSION => Ok(MarkerLoad::Ready(marker)),
                Ok(_) => Ok(MarkerLoad::Unsupported),
                Err(_) => Ok(MarkerLoad::Ready(Marker::new())),
            }
        }
        Err(error) if fsio::is_missing(&error) => Ok(MarkerLoad::Ready(Marker::new())),
        Err(error) => Err(error),
    }
}

fn save_marker(next_dir: &Path, marker: &Marker) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(marker)?;
    bytes.push(b'\n');
    fsio::write_atomic(&next_dir.join(MARKER_FILE), &bytes)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn same_directory(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let (a, b) = (norm(a), norm(b));
    if cfg!(any(windows, target_vendor = "apple")) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// Resolves the shipping Stable profile directory on the current host.
pub fn default_stable_profile() -> Option<PathBuf> {
    guard::stable_user_data(&guard::Environment::current())
}

/// Runs the synchronous startup phase against the host's default Stable profile.
pub fn run_sync_default(next_dir: &Path) -> SyncOutcome {
    let Some(stable_dir) = default_stable_profile() else {
        return SyncOutcome::default();
    };
    run_sync(&stable_dir, next_dir)
}

/// Runs the synchronous import phase (`settings`, `recentFiles`, `scanCleanup`, `assistantProviders`)
/// from `stable_dir` into `next_dir`, updating `stable-import.json`.
pub fn run_sync(stable_dir: &Path, next_dir: &Path) -> SyncOutcome {
    if same_directory(stable_dir, next_dir) {
        return SyncOutcome::default();
    }
    let mut marker = match load_marker(next_dir) {
        Ok(MarkerLoad::Ready(marker)) => marker,
        Ok(MarkerLoad::Unsupported) | Err(_) => return SyncOutcome::default(),
    };
    if marker.all_finished() {
        return SyncOutcome::default();
    }
    // Check that Stable's profile root exists as a real directory (never follow a symlink).
    match fs::symlink_metadata(stable_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            for part in Part::ALL {
                if !marker.part_finished(part) {
                    marker.record_done(part, false);
                }
            }
            let _ = save_marker(next_dir, &marker);
            return SyncOutcome::default();
        }
        Err(error) if fsio::is_missing(&error) => {
            for part in Part::ALL {
                if !marker.part_finished(part) {
                    marker.record_done(part, false);
                }
            }
            let _ = save_marker(next_dir, &marker);
            return SyncOutcome::default();
        }
        Err(_) => {
            for part in Part::ALL {
                if !marker.part_finished(part) {
                    marker.record_retry(part, false);
                }
            }
            let _ = save_marker(next_dir, &marker);
            return SyncOutcome::default();
        }
    }

    let mut copied = Vec::new();
    let mut dirty = false;
    for (part, importer) in SYNC_PARTS {
        if marker.part_finished(part) {
            continue;
        }
        dirty = true;
        match importer(stable_dir, next_dir) {
            StepResult::Done { copied: did_copy } => {
                marker.record_done(part, did_copy);
                if did_copy {
                    copied.push(part);
                }
            }
            StepResult::Retry { copied: did_copy } => {
                marker.record_retry(part, did_copy);
                if did_copy {
                    copied.push(part);
                }
            }
            StepResult::Refused => marker.record_done(part, false),
        }
    }

    let ocr_pending = if marker.part_finished(Part::OcrModels) {
        false
    } else {
        match fs::symlink_metadata(stable_dir.join("tessdata")) {
            Ok(meta) if meta.is_dir() => true,
            Ok(_) => {
                marker.record_done(Part::OcrModels, false);
                dirty = true;
                false
            }
            Err(error) if fsio::is_missing(&error) => {
                marker.record_done(Part::OcrModels, false);
                dirty = true;
                false
            }
            Err(_) => {
                marker.record_retry(Part::OcrModels, false);
                dirty = true;
                false
            }
        }
    };

    if dirty {
        let _ = save_marker(next_dir, &marker);
    }

    SyncOutcome {
        copied,
        ocr_pending,
        stable_dir: ocr_pending.then(|| stable_dir.to_path_buf()),
    }
}

type SyncImporter = fn(&Path, &Path) -> StepResult;

const SYNC_PARTS: [(Part, SyncImporter); 4] = [
    (Part::Settings, import_settings),
    (Part::RecentFiles, import_recent_files),
    (Part::ScanCleanup, import_scan_cleanup),
    (Part::AssistantProviders, import_assistant_providers),
];

/// The files `merge_profile` reads, relative to a profile.
pub(crate) const PROFILE_FILES: [&str; 7] = [
    "settings.json",
    recent::FILE,
    recent::OLDER_FILE,
    scan::preferences::FILE_NAME,
    scan::preferences::ORDER_FILE,
    "assistant/providers.json",
    "assistant/preferences.json",
];

/// Settings that Next has and `import_settings` does not take from Stable.
const NEXT_SETTINGS: [&str; 5] = [
    "agentMcpEnabled",
    "usageCountEnabled",
    "suppressDefaultViewerPrompt",
    "nativeWindowPlacement",
    "recentAnnotationColors",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Merged {
    /// Whether anything was new.
    pub any: bool,
    /// The files that could not be read here, or whose counterpart could not.
    pub refused: Vec<&'static str>,
}

/// Adds the choices in `from` to `profile`, where every value it already holds wins. Repeating it
/// changes nothing.
pub(crate) fn merge_profile(from: &Path, profile: &Path) -> io::Result<Merged> {
    let mut merged = Merged::default();
    let files: [(&str, SyncImporter); 8] = [
        ("settings.json", import_settings_of_next),
        ("settings.json", import_next_settings),
        // First the check: reading the lists moves a damaged older one aside.
        (recent::OLDER_FILE, check_older_recent_files),
        (recent::FILE, import_all_recent_files),
        (scan::preferences::FILE_NAME, import_scan_cleanup),
        (scan::preferences::FILE_NAME, import_scan_documents),
        ("assistant/providers.json", import_assistant_providers),
        ("assistant/preferences.json", import_assistant_preferences),
    ];
    for (file, importer) in files {
        match importer(from, profile) {
            StepResult::Done { copied } => merged.any |= copied,
            StepResult::Refused if merged.refused.contains(&file) => {}
            StepResult::Refused => merged.refused.push(file),
            StepResult::Retry { .. } => {
                return Err(io::Error::other(format!("{file} could not be copied")));
            }
        }
    }
    Ok(merged)
}

fn import_next_settings(from: &Path, profile: &Path) -> StepResult {
    let mut source = match read_next_json(&from.join("settings.json")) {
        ReadNextJson::Missing => return StepResult::Done { copied: false },
        ReadNextJson::Ok(value) => value,
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let path = profile.join("settings.json");
    let mut settings = match read_next_json(&path) {
        ReadNextJson::Missing => json!({ "version": 2 }),
        ReadNextJson::Ok(value) => value,
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    if ![&source, &settings]
        .into_iter()
        .all(crate::shell::settings::Settings::is_supported_schema)
    {
        return StepResult::Refused;
    }
    let mut changed = false;
    if consent::given_in_next(&source) {
        source[consent::ENABLED] = true.into();
    } else if source[consent::ENABLED] == true {
        // A question that was only open in Next is no yes.
        source[consent::ENABLED] = Value::Null;
    }
    for key in NEXT_SETTINGS {
        if settings.get(key).is_none()
            && let Some(value) = source.get(key).filter(|value| !value.is_null())
        {
            settings[key] = value.clone();
            changed = true;
        }
    }
    if !changed {
        return StepResult::Done { copied: false };
    }
    written(fsio::write_atomic(
        &path,
        format!("{settings:#}\n").as_bytes(),
    ))
}

fn import_all_recent_files(from: &Path, profile: &Path) -> StepResult {
    merged(recent::merge(from, profile))
}

/// `import_all_recent_files` leaves an older list out that it cannot read.
fn check_older_recent_files(from: &Path, _: &Path) -> StepResult {
    if recent::reads_older(from) {
        StepResult::Done { copied: false }
    } else {
        StepResult::Refused
    }
}

fn import_assistant_preferences(from: &Path, profile: &Path) -> StepResult {
    merged(crate::assistant::models::Preferences::merge(from, profile))
}

fn written(result: io::Result<()>) -> StepResult {
    match result {
        Ok(()) => StepResult::Done { copied: true },
        Err(_) => StepResult::Retry { copied: false },
    }
}

/// `None` stands for a file that could not be read.
fn merged(result: io::Result<Option<bool>>) -> StepResult {
    match result {
        Ok(Some(copied)) => StepResult::Done { copied },
        Ok(None) => StepResult::Refused,
        Err(_) => StepResult::Retry { copied: false },
    }
}

/// Moves the OCR models in `from` that `profile` lacks. Only complete models this version knows
/// are taken.
pub(crate) fn move_ocr_models(from: &Path, profile: &Path) -> io::Result<()> {
    move_ocr_models_with_pins(from, profile, |code| {
        registry::model(code).map(|model| (model.bytes, model.sha256.to_owned()))
    })
}

fn move_ocr_models_with_pins(
    from: &Path,
    profile: &Path,
    lookup_pin: impl Fn(&str) -> Option<(u64, String)>,
) -> io::Result<()> {
    let (from, to) = (from.join("tessdata"), profile.join("tessdata"));
    if !from.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    for name in fsio::list(&from)? {
        let Some((bytes, sha256)) = name.strip_suffix(".traineddata").and_then(&lookup_pin) else {
            continue;
        };
        let (source, target) = (from.join(&name), to.join(&name));
        let meta = source.symlink_metadata()?;
        if target.symlink_metadata().is_ok() || !meta.is_file() || meta.len() != bytes {
            continue;
        }
        let mut file = File::open(&source)?;
        let mut hasher = Sha256::new();
        let mut chunk = vec![0; COPY_CHUNK_BYTES];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            hasher.update(&chunk[..read]);
        }
        drop(file);
        if !witness::hex(&hasher.finalize()).eq_ignore_ascii_case(&sha256) {
            continue;
        }
        fsio::ensure_dir(&to)?;
        match fsio::move_to_missing(&source, &target, false) {
            // A download finished first.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    Ok(())
}

/// Runs the background OCR model import phase, updates `stable-import.json`, and returns
/// the combined single `ImportSummary` for the launch.
pub fn run_ocr_background(
    stable_dir: &Path,
    next_dir: &Path,
    copied_sync: Vec<Part>,
) -> ImportSummary {
    run_ocr_background_with_space(stable_dir, next_dir, copied_sync, |path| {
        installed::available_space(path)
    })
}

fn run_ocr_background_with_space(
    stable_dir: &Path,
    next_dir: &Path,
    mut copied_sync: Vec<Part>,
    available_space: impl Fn(&Path) -> io::Result<u64>,
) -> ImportSummary {
    let mut marker = match load_marker(next_dir) {
        Ok(MarkerLoad::Ready(marker)) => marker,
        Ok(MarkerLoad::Unsupported) | Err(_) => {
            return ImportSummary {
                copied: copied_sync,
            };
        }
    };
    if !marker.part_finished(Part::OcrModels) {
        let step = import_ocr_models(stable_dir, next_dir, &available_space);
        match step {
            StepResult::Done { copied } => {
                marker.record_done(Part::OcrModels, copied);
                if copied {
                    copied_sync.push(Part::OcrModels);
                }
            }
            StepResult::Retry { copied } => {
                marker.record_retry(Part::OcrModels, copied);
                if copied {
                    copied_sync.push(Part::OcrModels);
                }
            }
            StepResult::Refused => marker.record_done(Part::OcrModels, false),
        }
        let _ = save_marker(next_dir, &marker);
    }
    ImportSummary {
        copied: copied_sync,
    }
}

// ---- Part 1: Settings (`settings.json`)

fn import_settings(stable_dir: &Path, next_dir: &Path) -> StepResult {
    import_shared_settings(stable_dir, next_dir, false)
}

fn import_settings_of_next(from: &Path, profile: &Path) -> StepResult {
    import_shared_settings(from, profile, true)
}

/// `from_next`: the settings of Next go to EVB Viewer, else those of EVB Viewer to Next.
fn import_shared_settings(stable_dir: &Path, next_dir: &Path, from_next: bool) -> StepResult {
    let bytes = match read_stable_file(&stable_dir.join("settings.json"), MAX_JSON_BYTES) {
        ReadStable::Missing => return StepResult::Done { copied: false },
        ReadStable::Unsupported => return StepResult::Refused,
        ReadStable::Retry => return StepResult::Retry { copied: false },
        ReadStable::Ok(bytes) => bytes,
    };
    let parsed: Value = match bounded_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return StepResult::Refused,
    };
    if !crate::shell::settings::Settings::is_supported_schema(&parsed) {
        return StepResult::Refused;
    }
    let Some(stable) = parsed.as_object() else {
        return StepResult::Refused;
    };

    let next_path = next_dir.join("settings.json");
    let mut next_value = match read_next_json(&next_path) {
        ReadNextJson::Missing => json!({ "version": 2 }),
        ReadNextJson::Ok(value) => {
            if !crate::shell::settings::Settings::is_supported_schema(&value) {
                return StepResult::Refused;
            }
            value
        }
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let mut changed =
        crate::shell::unprotected_notice::take_over(&parsed, from_next, &mut next_value);
    let Some(next) = next_value.as_object_mut() else {
        return StepResult::Refused;
    };

    let mut merge_if_missing = |key: &str, value: Option<Value>, default_val: &Value| {
        if next.contains_key(key) {
            return;
        }
        if let Some(value) = value
            && &value != default_val
        {
            next.insert(key.to_owned(), value);
            changed = true;
        }
    };

    // Locale
    merge_if_missing(
        "locale",
        stable
            .get("locale")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(|code| {
                LANGUAGES
                    .iter()
                    .find(|(known, _)| known.eq_ignore_ascii_case(code))
                    .map(|(known, _)| json!(known))
            }),
        &json!("en"),
    );

    // Theme
    merge_if_missing(
        "theme",
        stable
            .get("theme")
            .and_then(Value::as_str)
            .filter(|t| matches!(*t, "light" | "dark"))
            .map(|t| json!(t)),
        &json!("light"),
    );

    // UI Scale
    merge_if_missing(
        "uiScale",
        stable
            .get("uiScale")
            .and_then(Value::as_str)
            .filter(|s| SCALES.contains(s))
            .map(|s| json!(s)),
        &json!("auto"),
    );

    // Default zoom preset
    merge_if_missing(
        "defaultZoomPreset",
        stable
            .get("defaultZoomPreset")
            .and_then(Value::as_str)
            .filter(|z| ZOOMS.contains(z))
            .map(|z| json!(z)),
        &json!("fit-width"),
    );

    // Default view mode
    merge_if_missing(
        "defaultViewMode",
        stable
            .get("defaultViewMode")
            .and_then(Value::as_str)
            .and_then(ViewMode::from_json_str)
            .map(|m| json!(m.as_str())),
        &json!(ViewMode::default().as_str()),
    );

    // Booleans with Next defaults
    let bool_fields: &[(&str, bool)] = &[
        ("defaultContinuousScroll", true),
        ("rememberDocumentView", false),
        ("equalizePageWidths", false),
        ("systemTitleBar", false),
        ("optimizePdfOnSaveAs", false),
        ("assistantPanelEnabled", false),
        ("penTabletMode", false),
        ("annotationKeepActive", false),
    ];
    for &(key, default_bool) in bool_fields {
        merge_if_missing(
            key,
            stable.get(key).and_then(Value::as_bool).map(Value::Bool),
            &Value::Bool(default_bool),
        );
    }

    // Default annotation colour
    merge_if_missing(
        "defaultAnnotationColor",
        stable
            .get("defaultAnnotationColor")
            .and_then(Value::as_str)
            .and_then(normalize_hex_color_opt)
            .map(Value::String),
        &json!(DEFAULT_ANNOTATION_COLOR),
    );

    // Author name (skip if empty or equal to OS username default)
    let default_author = os_username();
    merge_if_missing(
        "authorName",
        stable
            .get("authorName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| {
                json!(
                    name.chars()
                        .take(MAX_AUTHOR_NAME_LENGTH)
                        .collect::<String>()
                )
            }),
        &json!(default_author),
    );

    // Tab memory policy
    merge_if_missing(
        "tabMemoryPolicy",
        stable
            .get("tabMemoryPolicy")
            .and_then(Value::as_str)
            .and_then(TabMemoryPolicy::from_json_str)
            .map(|p| json!(p.as_str())),
        &json!(TabMemoryPolicy::default().as_str()),
    );

    // Performance mode
    merge_if_missing(
        "performanceMode",
        stable
            .get("performanceMode")
            .and_then(Value::as_str)
            .and_then(PerformanceMode::from_json_str)
            .map(|m| json!(m.as_str())),
        &json!(PerformanceMode::default().as_str()),
    );

    // Pen pressure
    merge_if_missing(
        "penPressure",
        stable
            .get("penPressure")
            .and_then(Value::as_str)
            .and_then(PenPressure::from_json_str)
            .map(|p| json!(p.as_str())),
        &json!(PenPressure::default().as_str()),
    );

    // Panel widths
    merge_if_missing(
        "sidebarWidth",
        stable
            .get("sidebarWidth")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| {
                json!(clamp_panel_width(
                    Some(v),
                    SIDEBAR_WIDTH_MIN,
                    SIDEBAR_WIDTH_MAX,
                    SIDEBAR_WIDTH_DEFAULT,
                ))
            }),
        &json!(SIDEBAR_WIDTH_DEFAULT),
    );
    merge_if_missing(
        "assistantWidth",
        stable
            .get("assistantWidth")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| {
                json!(clamp_panel_width(
                    Some(v),
                    ASSISTANT_WIDTH_MIN,
                    ASSISTANT_WIDTH_MAX,
                    ASSISTANT_WIDTH_DEFAULT,
                ))
            }),
        &json!(ASSISTANT_WIDTH_DEFAULT),
    );

    // Per-tool annotationStyles (merged per subkey so Next's edits win)
    if let Some(stable_styles) = stable.get("annotationStyles").and_then(Value::as_object) {
        changed |= merge_annotation_styles(stable_styles, next);
    }

    if !changed {
        return StepResult::Done { copied: false };
    }
    if next.get("version").and_then(Value::as_u64).unwrap_or(0) < 2 {
        next.insert("version".into(), json!(2));
    }
    let Ok(mut bytes) = serde_json::to_vec_pretty(&next_value) else {
        return StepResult::Done { copied: false };
    };
    bytes.push(b'\n');
    match fsio::write_atomic(&next_path, &bytes) {
        Ok(()) => StepResult::Done { copied: true },
        Err(_) => StepResult::Retry { copied: false },
    }
}

fn merge_annotation_styles(
    stable_styles: &Map<String, Value>,
    next_settings: &mut Map<String, Value>,
) -> bool {
    let defaults = AnnotationStyles::default();
    let existing = next_settings
        .get("annotationStyles")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut merged = existing.clone();
    let mut changed = false;

    let opt_color_keys = [
        "highlightColor",
        "underlineColor",
        "strikethroughColor",
        "squigglyColor",
        "inkColor",
        "shapeColor",
    ];
    for key in opt_color_keys {
        if existing.contains_key(key) {
            continue;
        }
        if let Some(color) = stable_styles
            .get(key)
            .and_then(Value::as_str)
            .and_then(normalize_hex_color_opt)
        {
            merged.insert(key.to_owned(), json!(color));
            changed = true;
        }
    }
    if !existing.contains_key("shapeFillColor")
        && let Some(color) = stable_styles
            .get("shapeFillColor")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().eq_ignore_ascii_case("transparent"))
            .and_then(normalize_hex_color_opt)
    {
        merged.insert("shapeFillColor".into(), json!(color));
        changed = true;
    }
    for (key, default_color) in [
        ("noteColor", defaults.note_color.as_str()),
        ("textColor", defaults.text_color.as_str()),
    ] {
        if existing.contains_key(key) {
            continue;
        }
        if let Some(color) = stable_styles
            .get(key)
            .and_then(Value::as_str)
            .and_then(normalize_hex_color_opt)
            && color != default_color
        {
            merged.insert(key.to_owned(), json!(color));
            changed = true;
        }
    }
    let numeric_keys: &[(&str, f64, f64, f64)] = &[
        ("highlightOpacity", defaults.highlight_opacity, 0.0, 1.0),
        ("underlineOpacity", defaults.underline_opacity, 0.0, 1.0),
        (
            "strikethroughOpacity",
            defaults.strikethrough_opacity,
            0.0,
            1.0,
        ),
        ("squigglyOpacity", defaults.squiggly_opacity, 0.0, 1.0),
        ("inkOpacity", defaults.ink_opacity, 0.0, 1.0),
        ("shapeOpacity", defaults.shape_opacity, 0.0, 1.0),
        (
            "inkThickness",
            defaults.ink_thickness,
            STROKE_WIDTH_MIN,
            STROKE_WIDTH_MAX,
        ),
        ("textSize", defaults.text_size, TEXT_SIZE_MIN, TEXT_SIZE_MAX),
        (
            "shapeStrokeWidth",
            defaults.shape_stroke_width,
            STROKE_WIDTH_MIN,
            STROKE_WIDTH_MAX,
        ),
    ];
    for &(key, default_val, min, max) in numeric_keys {
        if existing.contains_key(key) {
            continue;
        }
        if let Some(value) = stable_styles
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
        {
            let clamped = value.clamp(min, max);
            if (clamped - default_val).abs() > f64::EPSILON {
                merged.insert(key.to_owned(), json!(clamped));
                changed = true;
            }
        }
    }

    if changed {
        next_settings.insert("annotationStyles".into(), Value::Object(merged));
    }
    changed
}

// ---- Part 2: Recent files and reading positions (`recentFiles.json`)

fn valid_reading_view(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let current_page = obj.get("currentPage")?.as_u64().filter(|&p| p >= 1)?;
    let page_count = obj.get("pageCount")?.as_u64().filter(|&p| p >= 1)?;
    if current_page > page_count {
        return None;
    }
    let zoom = obj
        .get("zoom")?
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let zoom_mode = obj
        .get("zoomMode")?
        .as_str()
        .filter(|m| matches!(*m, "custom" | "fit-height" | "fit-width"))?;
    let view_mode = obj
        .get("viewMode")?
        .as_str()
        .filter(|m| matches!(*m, "single" | "facing" | "facing-first-single"))?;
    let continuous_scroll = obj.get("continuousScroll")?.as_bool()?;
    let view_rotation = obj
        .get("viewRotation")?
        .as_u64()
        .filter(|r| matches!(*r, 0 | 90 | 180 | 270))?;
    let source_size = obj.get("sourceSize")?.as_u64()?;
    let source_modified_at_ms = obj
        .get("sourceModifiedAtMs")?
        .as_f64()
        .filter(|v| v.is_finite())?;

    let mut clean = json!({
        "currentPage": current_page,
        "pageCount": page_count,
        "zoom": zoom,
        "zoomMode": zoom_mode,
        "viewMode": view_mode,
        "continuousScroll": continuous_scroll,
        "viewRotation": view_rotation,
        "sourceSize": source_size,
        "sourceModifiedAtMs": source_modified_at_ms,
    });
    if let Some(anchor) = obj.get("anchor").filter(|v| !v.is_null()) {
        let anchor_obj = anchor.as_object()?;
        let anchor_page = anchor_obj
            .get("page")?
            .as_u64()
            .filter(|&p| p >= 1 && p <= page_count)?;
        let frac = |k: &str| {
            anchor_obj
                .get(k)?
                .as_f64()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        };
        let affinity = anchor_obj
            .get("affinity")?
            .as_str()
            .filter(|a| matches!(*a, "start" | "center" | "end"))?;
        clean["anchor"] = json!({
            "page": anchor_page,
            "pageXFraction": frac("pageXFraction")?,
            "pageYFraction": frac("pageYFraction")?,
            "viewportXFraction": frac("viewportXFraction")?,
            "viewportYFraction": frac("viewportYFraction")?,
            "affinity": affinity,
        });
    }
    Some(clean)
}

#[derive(Clone)]
struct StableRecentEntry {
    original_path: String,
    timestamp: i64,
    value: Value,
    reading_view: Option<Value>,
}

fn parse_stable_recent_entry(raw: &Value) -> Option<StableRecentEntry> {
    let obj = raw.as_object()?;
    let original_path = obj.get("originalPath")?.as_str()?;
    if !Path::new(original_path).is_absolute() {
        return None;
    }
    if let Some(backend) = obj.get("backend").and_then(Value::as_str)
        && backend != "electron"
    {
        return None;
    }
    let file_name = obj.get("fileName")?.as_str()?;
    let timestamp = obj
        .get("timestamp")?
        .as_f64()
        .filter(|t| t.is_finite())?
        .trunc() as i64;
    let file_size = obj.get("fileSize")?.as_f64()? as u64;
    let modified_at = obj
        .get("modifiedAt")
        .and_then(Value::as_f64)
        .filter(|t| t.is_finite())
        .map(|t| t.trunc() as i64);
    let reading_view = obj.get("readingView").and_then(valid_reading_view);

    let mut clean = json!({
        "originalPath": original_path,
        "backend": "electron",
        "fileName": file_name,
        "timestamp": timestamp,
        "fileSize": file_size,
    });
    if let Some(modified_at) = modified_at {
        clean["modifiedAt"] = json!(modified_at);
    }
    if let Some(view) = &reading_view {
        clean["readingView"] = view.clone();
    }
    // Validate deserializability against Next's `recent::Entry`.
    serde_json::from_value::<recent::Entry>(clean.clone()).ok()?;
    Some(StableRecentEntry {
        original_path: original_path.to_owned(),
        timestamp,
        value: clean,
        reading_view,
    })
}

fn import_recent_files(stable_dir: &Path, next_dir: &Path) -> StepResult {
    let bytes = match read_stable_file(&stable_dir.join("recentFiles.json"), MAX_JSON_BYTES) {
        ReadStable::Missing => return StepResult::Done { copied: false },
        ReadStable::Unsupported => return StepResult::Refused,
        ReadStable::Retry => return StepResult::Retry { copied: false },
        ReadStable::Ok(bytes) => bytes,
    };
    let parsed: Value = match bounded_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return StepResult::Refused,
    };
    let Some(stable_obj) = parsed.as_object() else {
        return StepResult::Refused;
    };
    // Stable takes a version that is no number for the first one.
    if stable_obj
        .get("version")
        .and_then(Value::as_f64)
        .is_some_and(|version| version != 1.0)
    {
        return StepResult::Refused;
    }
    let Some(stable_files) = stable_obj.get("files").and_then(Value::as_array) else {
        return StepResult::Refused;
    };

    // Parse valid Stable entries, deduplicating by path (newest timestamp wins).
    let mut stable_entries: Vec<StableRecentEntry> = stable_files
        .iter()
        .filter_map(parse_stable_recent_entry)
        .collect();
    stable_entries.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
    let mut seen_stable = HashSet::new();
    stable_entries.retain(|entry| seen_stable.insert(entry.original_path.clone()));

    let next_path = next_dir.join("recentFiles.json");
    let mut next_value = match read_next_json(&next_path) {
        ReadNextJson::Missing => json!({ "version": 1, "files": [] }),
        ReadNextJson::Ok(value) => {
            if !crate::shell::settings::Settings::is_supported_schema(&value) {
                return StepResult::Refused;
            }
            value
        }
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let Some(next_obj) = next_value.as_object_mut() else {
        return StepResult::Refused;
    };
    if next_obj
        .get("version")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        != 1.0
    {
        return StepResult::Refused;
    }
    let mut next_files: Vec<Value> = next_obj
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut changed = false;
    let mut next_paths = HashSet::new();

    // Next's existing entries stay first; fill only a missing readingView for matching paths.
    for entry in next_files.iter_mut().take(recent::LIMIT) {
        let Some(path_str) = entry
            .get("originalPath")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        next_paths.insert(path_str.clone());
        let has_view = entry.get("readingView").is_some_and(|v| !v.is_null());
        if !has_view
            && let Some(stable_match) = stable_entries.iter().find(|s| s.original_path == path_str)
            && let Some(view) = &stable_match.reading_view
            && let Some(obj) = entry.as_object_mut()
        {
            obj.insert("readingView".into(), view.clone());
            changed = true;
        }
    }

    // Fill remaining slots up to LIMIT with Stable entries sorted newest-first by timestamp.
    // This runs before the first window and a network folder can stall a stat, so no listed file
    // is probed here: the session's background scan marks the missing ones.
    for entry in stable_entries {
        if next_files.len() >= recent::LIMIT {
            break;
        }
        if next_paths.contains(&entry.original_path) {
            continue;
        }
        next_paths.insert(entry.original_path);
        next_files.push(entry.value);
        changed = true;
    }

    if !changed {
        return StepResult::Done { copied: false };
    }
    next_obj.insert("version".into(), json!(1));
    next_obj.insert("files".into(), Value::Array(next_files));
    let Ok(mut bytes) = serde_json::to_vec_pretty(&next_value) else {
        return StepResult::Done { copied: false };
    };
    bytes.push(b'\n');
    match fsio::write_atomic(&next_path, &bytes) {
        Ok(()) => StepResult::Done { copied: true },
        Err(_) => StepResult::Retry { copied: false },
    }
}

// ---- Part 3: Scan cleanup general choices (`scan-cleanup-settings.json`, no per-document overrides)

fn import_scan_cleanup(stable_dir: &Path, next_dir: &Path) -> StepResult {
    use scan::preferences::{self, ORDER_FILE, WRITE, publish};
    let _held = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = match read_stable_file(&preferences::path(stable_dir), MAX_JSON_BYTES) {
        ReadStable::Missing => return StepResult::Done { copied: false },
        ReadStable::Unsupported => return StepResult::Refused,
        ReadStable::Retry => return StepResult::Retry { copied: false },
        ReadStable::Ok(bytes) => bytes,
    };
    let record = match read_stable_file(&stable_dir.join(ORDER_FILE), 1024) {
        ReadStable::Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        ReadStable::Retry => return StepResult::Retry { copied: false },
        _ => None,
    };
    let Ok(parsed) = bounded_json::from_slice::<Value>(&bytes) else {
        return StepResult::Refused;
    };
    let Some(stable_general) = preferences::decode_general(&parsed, record) else {
        return StepResult::Refused;
    };
    let Value::Object(stable_settings) = preferences::preferences_value(&stable_general) else {
        return StepResult::Refused;
    };
    let defaults = preferences::preferences_value(&Default::default());
    let mut next_value = match read_next_json(&preferences::path(next_dir)) {
        ReadNextJson::Missing => json!({"schemaVersion": 2}),
        ReadNextJson::Ok(value) if matches!(value["schemaVersion"].as_u64(), Some(1 | 2)) => value,
        ReadNextJson::Ok(_) | ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let mut next_settings = next_value["settings"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if next_value["schemaVersion"] == 1 {
        preferences::migrate_pre_ink_settings(&mut next_settings);
    }

    let target = preferences::read_order(next_dir);
    let blocked = target.is_err();
    let keep =
        !matches!(target, Ok(None)) || next_settings.get("readingOrder") == Some(&json!("rtl"));
    let order = (!keep && (record.is_some() || stable_settings.contains_key("readingOrder")))
        .then_some(stable_general.reading_order);
    let count = next_settings.len();
    for (key, value) in stable_settings {
        if key == "readingOrder" {
            if !keep {
                next_settings.insert(key, value);
            }
        } else if defaults.get(&key) != Some(&value) {
            next_settings.entry(key).or_insert(value);
        }
    }
    let done = |copied| match blocked {
        true => StepResult::Refused,
        false => StepResult::Done { copied },
    };
    if next_settings.len() == count && order.is_none() {
        return done(false);
    }
    next_value["schemaVersion"] = json!(2);
    next_value["settings"] = Value::Object(next_settings);
    if !next_value["documentOverrides"].is_object() {
        next_value["documentOverrides"] = json!({});
    }
    match publish(next_dir, order, &next_value) {
        Ok(()) => done(true),
        Err(_) => StepResult::Retry { copied: false },
    }
}

/// The Scan Cleanup choices of single documents, by the SHA-256 of the file. An entry that is here
/// wins, and the ones used last come first while there is room.
fn import_scan_documents(from: &Path, profile: &Path) -> StepResult {
    let _held = scan::preferences::WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    const DOCUMENTS: &str = "documentOverrides";
    const MAX_DOCUMENTS: usize = 50;
    let source = match read_next_json(&scan::preferences::path(from)) {
        ReadNextJson::Missing => return StepResult::Done { copied: false },
        ReadNextJson::Ok(value) => value,
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let theirs = match source.get(DOCUMENTS) {
        None => return StepResult::Done { copied: false },
        Some(Value::Object(entries)) => entries,
        Some(_) => return StepResult::Refused,
    };
    let path = scan::preferences::path(profile);
    let mut target = match read_next_json(&path) {
        ReadNextJson::Missing => json!({ "schemaVersion": 2, "settings": {} }),
        ReadNextJson::Ok(value) => value,
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    if ![&source, &target]
        .iter()
        .all(|value| matches!(value["schemaVersion"].as_u64(), Some(1 | 2)))
    {
        return StepResult::Refused;
    }
    if target.get(DOCUMENTS).is_none() {
        target[DOCUMENTS] = json!({});
    }
    let Some(ours) = target[DOCUMENTS].as_object_mut() else {
        return StepResult::Refused;
    };
    let mut cleaned = false;
    ours.retain(|_, entry| {
        if let Some(fields) = entry.as_object_mut()
            && fields.remove(scan::preferences::LEGACY_DETECTION).is_some()
        {
            cleaned = true;
            return fields.keys().any(|key| key != "lastUsedAtMs");
        }
        true
    });
    let mut new: Vec<(String, Value)> = theirs
        .iter()
        .filter_map(|(hash, entry)| {
            if hash.len() != 64
                || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                || ours.keys().any(|here| here.eq_ignore_ascii_case(hash))
            {
                return None;
            }
            let mut fields = entry.as_object()?.clone();
            let dropped = fields.remove(scan::preferences::LEGACY_DETECTION).is_some()
                && !fields.keys().any(|key| key != "lastUsedAtMs");
            (!dropped).then(|| (hash.to_ascii_lowercase(), Value::Object(fields)))
        })
        .collect();
    let used = |entry: &Value| entry["lastUsedAtMs"].as_f64().unwrap_or_default();
    new.sort_by(|(_, a), (_, b)| used(b).total_cmp(&used(a)));
    new.truncate(MAX_DOCUMENTS.saturating_sub(ours.len()));
    let copied = !new.is_empty();
    if !copied && !cleaned {
        return StepResult::Done { copied: false };
    }
    for (hash, entry) in new {
        ours.insert(hash, entry);
    }
    let Ok(mut bytes) = serde_json::to_vec_pretty(&target) else {
        return StepResult::Refused;
    };
    bytes.push(b'\n');
    match fsio::write_atomic(&path, &bytes) {
        Ok(()) => StepResult::Done { copied },
        Err(_) => StepResult::Retry { copied: false },
    }
}

// ---- Part 4: Assistant accounts without secrets (`assistant/providers.json`)

fn sanitize_provider_instance(raw: &Value) -> Option<(String, Value, bool)> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let driver = obj.get("driver")?.as_str()?;
    if !matches!(driver, "codex" | "claude" | "pi") {
        return None;
    }
    let display_name = obj.get("displayName")?.as_str()?;
    let enabled = obj.get("enabled")?.as_bool()?;

    let mut clean = Map::new();
    clean.insert("id".into(), json!(id));
    clean.insert("driver".into(), json!(driver));
    clean.insert("displayName".into(), json!(display_name));
    clean.insert("enabled".into(), json!(enabled));

    let mut customized = !matches!((driver, id), ("codex", "codex") | ("claude", "claude"))
        || !enabled
        || !display_name.eq_ignore_ascii_case(driver);

    if let Some(color) = obj
        .get("accentColor")
        .and_then(Value::as_str)
        .and_then(accent)
    {
        clean.insert("accentColor".into(), json!(color));
        customized = true;
    }

    for key in ["binaryPath", "homePath", "shadowHomePath"] {
        if let Some(path) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            clean.insert(key.into(), json!(path));
            customized = true;
        }
    }

    let launch_args_secret = obj.get("launchArgsSecret") == Some(&Value::Bool(true))
        || obj.get("launchArgsEncrypted").is_some_and(|v| !v.is_null());
    if launch_args_secret {
        // Strip launchArgsEncrypted and any plaintext launchArgs when marked secret.
        clean.insert("launchArgsSecret".into(), json!(true));
        customized = true;
    } else if let Some(args) = obj
        .get("launchArgs")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        clean.insert("launchArgs".into(), json!(args));
        customized = true;
    }

    if let Some(env_list) = obj.get("environment").and_then(Value::as_array) {
        let mut sanitized_env = Vec::new();
        for entry in env_list {
            let Some(entry_obj) = entry.as_object() else {
                continue;
            };
            let Some(name) = entry_obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let is_secret = entry_obj.get("secret") == Some(&Value::Bool(true))
                || entry_obj.get("encrypted").is_some_and(|v| !v.is_null());
            if is_secret {
                // Keep only the variable name + secret flag; mark untransferred values so
                // prepare() blocks until re-entered (distinct from an intentionally blank secret).
                let had_value = ["encrypted", "value"].into_iter().any(|k| {
                    entry_obj
                        .get(k)
                        .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.is_empty()))
                }) || entry_obj.get("needsReauthorization")
                    == Some(&Value::Bool(true));
                sanitized_env.push(if had_value {
                    json!({ "name": name, "secret": true, "needsReauthorization": true })
                } else {
                    json!({ "name": name, "secret": true })
                });
            } else if let Some(value) = entry_obj.get("value").and_then(Value::as_str) {
                sanitized_env.push(json!({ "name": name, "secret": false, "value": value }));
            }
        }
        if !sanitized_env.is_empty() {
            clean.insert("environment".into(), Value::Array(sanitized_env));
            customized = true;
        }
    }

    if let Some(models) = obj.get("customModels").and_then(Value::as_array) {
        let mut sanitized_models = Vec::new();
        for model in models {
            let Some(model_obj) = model.as_object() else {
                continue;
            };
            let Some(slug) = model_obj
                .get("slug")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128)
            else {
                continue;
            };
            let mut m = json!({ "slug": slug });
            if let Some(name) = model_obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m["name"] = json!(name);
            }
            sanitized_models.push(m);
        }
        if !sanitized_models.is_empty() {
            clean.insert("customModels".into(), Value::Array(sanitized_models));
            customized = true;
        }
    }

    if let Some(hidden) = obj.get("hiddenModels").and_then(Value::as_array) {
        let sanitized_hidden: Vec<Value> = hidden
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| json!(s))
            .collect();
        if !sanitized_hidden.is_empty() {
            clean.insert("hiddenModels".into(), Value::Array(sanitized_hidden));
            customized = true;
        }
    }

    Some((id.to_owned(), Value::Object(clean), customized))
}

/// Validates Stable's `assistant/providers.json` top-level object and version (`== 1`).
fn validate_stable_providers(value: &Value) -> Option<&Vec<Value>> {
    let record = value.as_object()?;
    if record.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    record.get("instances").and_then(Value::as_array)
}

fn is_language_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn import_assistant_providers(stable_dir: &Path, next_dir: &Path) -> StepResult {
    let stable_path = stable_dir.join("assistant").join("providers.json");
    let bytes = match read_stable_file(&stable_path, MAX_JSON_BYTES) {
        ReadStable::Missing => return StepResult::Done { copied: false },
        ReadStable::Unsupported => return StepResult::Refused,
        ReadStable::Retry => return StepResult::Retry { copied: false },
        ReadStable::Ok(bytes) => bytes,
    };
    let parsed: Value = match bounded_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return StepResult::Refused,
    };
    let Some(stable_instances) = validate_stable_providers(&parsed) else {
        return StepResult::Refused;
    };

    let sanitized: Vec<(String, Value, bool)> = stable_instances
        .iter()
        .filter_map(sanitize_provider_instance)
        .collect();
    if !sanitized.iter().any(|(_, _, customized)| *customized) {
        return StepResult::Done { copied: false };
    }

    let next_path = next_dir.join("assistant").join("providers.json");
    let mut next_value = match read_next_json(&next_path) {
        ReadNextJson::Missing => json!({ "version": 1, "instances": [] }),
        ReadNextJson::Ok(value) => {
            if validate_stable_providers(&value).is_none() {
                return StepResult::Refused;
            }
            value
        }
        ReadNextJson::Corrupt => return StepResult::Refused,
        ReadNextJson::IoError => return StepResult::Retry { copied: false },
    };
    let Some(next_instances) = next_value
        .get_mut("instances")
        .and_then(Value::as_array_mut)
    else {
        return StepResult::Refused;
    };

    let mut existing_ids: HashSet<String> = next_instances
        .iter()
        .filter_map(|inst| inst.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut changed = false;
    for (id, value, customized) in sanitized {
        if !customized || existing_ids.contains(&id) {
            continue;
        }
        existing_ids.insert(id);
        next_instances.push(value);
        changed = true;
    }

    if !changed {
        return StepResult::Done { copied: false };
    }
    let Ok(mut bytes) = serde_json::to_vec_pretty(&next_value) else {
        return StepResult::Done { copied: false };
    };
    bytes.push(b'\n');
    match fsio::write_atomic(&next_path, &bytes) {
        Ok(()) => StepResult::Done { copied: true },
        Err(_) => StepResult::Retry { copied: false },
    }
}

// ---- Part 5: Verified OCR language models (`tessdata/*.traineddata`)

enum ModelCopyOutcome {
    Copied,
    Skipped,
    Retryable,
}

fn copy_verified_model(
    src: &Path,
    dest: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
    available_space: &dyn Fn(&Path) -> io::Result<u64>,
) -> ModelCopyOutcome {
    let before = match fs::symlink_metadata(src) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() != expected_bytes {
                return ModelCopyOutcome::Skipped;
            }
            FileStamp::from_meta(&meta)
        }
        Err(error) if fsio::is_missing(&error) => return ModelCopyOutcome::Skipped,
        Err(_) => return ModelCopyOutcome::Retryable,
    };

    // Never overwrite a model already present in Next.
    match fs::symlink_metadata(dest) {
        Ok(_) => return ModelCopyOutcome::Skipped,
        Err(error) if fsio::is_missing(&error) => {}
        Err(_) => return ModelCopyOutcome::Retryable,
    }

    let Some(parent) = dest.parent() else {
        return ModelCopyOutcome::Skipped;
    };
    let required = expected_bytes.saturating_add(OCR_FREE_HEADROOM_BYTES);
    match available_space(parent) {
        Ok(free) if free >= required => {}
        Ok(_) | Err(_) => return ModelCopyOutcome::Retryable,
    }

    if fsio::ensure_dir(parent).is_err() {
        return ModelCopyOutcome::Retryable;
    }

    let mut temp_name = dest.file_name().unwrap_or_default().to_os_string();
    temp_name.push(format!(".{}.import.tmp", fsio::random_uuid()));
    let temp = parent.join(temp_name);

    let streamed = (|| -> Result<(u64, String), io::Error> {
        let mut reader = File::open(src)?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; COPY_CHUNK_BYTES];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > expected_bytes {
                return Err(io::Error::other("source grew past pinned size"));
            }
            hasher.update(&buf[..n]);
            writer.write_all(&buf[..n])?;
        }
        fsio::sync_file(&writer)?;
        Ok((total, witness::hex(&hasher.finalize())))
    })();

    let (copied_bytes, digest) = match streamed {
        Ok(result) => result,
        Err(_) => {
            let _ = fs::remove_file(&temp);
            return ModelCopyOutcome::Retryable;
        }
    };

    // Detect concurrent changes in Stable while streaming.
    let after = match fs::symlink_metadata(src) {
        Ok(meta) if meta.is_file() => FileStamp::from_meta(&meta),
        _ => {
            let _ = fs::remove_file(&temp);
            return ModelCopyOutcome::Retryable;
        }
    };
    if after != before {
        let _ = fs::remove_file(&temp);
        return ModelCopyOutcome::Retryable;
    }

    // Wrong size or checksum mismatch on a stable file means damaged source: skip permanently.
    if copied_bytes != expected_bytes || !digest.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(&temp);
        return ModelCopyOutcome::Skipped;
    }

    // Double-check destination was not created concurrently before committing.
    if fs::symlink_metadata(dest).is_ok() {
        let _ = fs::remove_file(&temp);
        return ModelCopyOutcome::Skipped;
    }

    let placed = crate::store::gate::write()
        .and_then(|_write| fsio::retry_windows(|| fs::rename(&temp, dest)));
    if placed.is_err() {
        let _ = fs::remove_file(&temp);
        return ModelCopyOutcome::Retryable;
    }
    let _ = fsio::sync_dir(parent);
    ModelCopyOutcome::Copied
}

fn import_ocr_models(
    stable_dir: &Path,
    next_dir: &Path,
    available_space: &dyn Fn(&Path) -> io::Result<u64>,
) -> StepResult {
    import_ocr_models_with_pins(stable_dir, next_dir, available_space, |code| {
        registry::model(code).map(|m| (m.bytes, m.sha256.to_owned()))
    })
}

// The importer runs once under the profile's instance claim. An interrupted
// copy can leave a private sibling temporary file; no other files belong to it.
fn clean_import_temps(next_tess: &Path, known: impl Fn(&str) -> bool) {
    if !fs::symlink_metadata(next_tess).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(next_tess) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((code, id)) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".import.tmp"))
            .and_then(|n| n.split_once(".traineddata."))
        else {
            continue;
        };
        let id = id.as_bytes();
        if !is_language_code(code)
            || !known(code)
            || id.len() != 36
            || id[14] != b'4'
            || !id.iter().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    *b == b'-'
                } else {
                    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
                }
            })
            || !entry.file_type().is_ok_and(|ty| ty.is_file())
        {
            continue;
        }
        if let Err(error) = fs::remove_file(entry.path()) {
            log::warn!("discarding an incomplete OCR model import failed: {error}");
        }
    }
}

fn import_ocr_models_with_pins(
    stable_dir: &Path,
    next_dir: &Path,
    available_space: &dyn Fn(&Path) -> io::Result<u64>,
    lookup_pin: impl Fn(&str) -> Option<(u64, String)>,
) -> StepResult {
    let next_tess = next_dir.join("tessdata");
    clean_import_temps(&next_tess, |code| lookup_pin(code).is_some());
    let stable_tess = stable_dir.join("tessdata");
    match fs::symlink_metadata(&stable_tess) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return StepResult::Done { copied: false },
        Err(error) if fsio::is_missing(&error) => return StepResult::Done { copied: false },
        Err(_) => return StepResult::Retry { copied: false },
    }
    let mut entries = match fs::read_dir(&stable_tess) {
        Ok(read_dir) => read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect::<Vec<_>>(),
        Err(_) => return StepResult::Retry { copied: false },
    };
    entries.sort();

    let mut copied_any = false;
    let mut retryable_any = false;

    for name in entries {
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(code) = name_str.strip_suffix(".traineddata") else {
            continue;
        };
        if !is_language_code(code) {
            continue;
        }
        let Some((expected_bytes, expected_sha256)) = lookup_pin(code) else {
            continue;
        };
        let src = stable_tess.join(&name);
        let dest = next_tess.join(&name);
        match copy_verified_model(
            &src,
            &dest,
            expected_bytes,
            &expected_sha256,
            available_space,
        ) {
            ModelCopyOutcome::Copied => copied_any = true,
            ModelCopyOutcome::Skipped => {}
            ModelCopyOutcome::Retryable => retryable_any = true,
        }
    }

    if retryable_any {
        StepResult::Retry { copied: copied_any }
    } else {
        StepResult::Done { copied: copied_any }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sha256_hex(bytes: &[u8]) -> String {
        witness::hex(&Sha256::digest(bytes))
    }

    fn write_json(path: &Path, value: &Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn sample_reading_view(page: u64, pages: u64) -> Value {
        json!({
            "currentPage": page,
            "pageCount": pages,
            "zoom": 1.25,
            "zoomMode": "custom",
            "viewMode": "facing",
            "continuousScroll": true,
            "viewRotation": 0,
            "sourceSize": 1024,
            "sourceModifiedAtMs": 1_700_000_000_000.5,
        })
    }

    fn sample_reading_view_for(path: &Path, page: u64, pages: u64) -> Value {
        let meta = fs::metadata(path).unwrap();
        let modified = meta
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as f64
            / 1e6;
        let mut view = sample_reading_view(page, pages);
        view["sourceSize"] = json!(meta.len());
        view["sourceModifiedAtMs"] = json!(modified);
        view
    }

    #[test]
    fn imports_full_synthetic_stable_profile_and_strips_secrets_and_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        let docs = dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let book = docs.join("book.pdf");
        fs::write(&book, b"%PDF-1.4\n").unwrap();

        // Synthetic Stable settings.json (including excluded keys that must not copy).
        write_json(
            &stable.join("settings.json"),
            &json!({
                "version": 2,
                "locale": "de",
                "theme": "dark",
                "uiScale": "comfortable",
                "defaultZoomPreset": "125",
                "defaultViewMode": "facing",
                "defaultContinuousScroll": false,
                "rememberDocumentView": true,
                "equalizePageWidths": true,
                "defaultAnnotationColor": "#1A2B3C",
                "annotationStyles": {
                    "highlightColor": "#FF00AA",
                    "inkThickness": 3.5,
                    "noteColor": "#f59e0b"
                },
                "authorName": "Ada Lovelace",
                "assistantPanelEnabled": true,
                "agentMcpEnabled": true,
                "updateChannel": "nightly",
                "skippedUpdateVersion": "0.1.999",
                "clientDiagnosticsPreference": "granted",
                "usageCountEnabled": false,
                "usageCountLastSentDay": "2026-12-22",
                "suppressDefaultViewerPrompt": true,
                "unknownFutureKey": "ignore-me"
            }),
        );

        // Synthetic Stable recentFiles.json with readingView matching book.pdf's on-disk version.
        write_json(
            &stable.join("recentFiles.json"),
            &json!({
                "version": 1,
                "files": [{
                    "originalPath": book.to_string_lossy(),
                    "backend": "electron",
                    "fileName": "book.pdf",
                    "timestamp": 1_700_000_000_000i64,
                    "fileSize": 9,
                    "readingView": sample_reading_view_for(&book, 3, 12),
                }]
            }),
        );

        // Synthetic Stable scan-cleanup-settings.json with both general and per-document overrides.
        write_json(
            &stable.join("scan-cleanup-settings.json"),
            &json!({
                "schemaVersion": 2,
                "settings": {
                    "binarization": "sauvola",
                    "readingOrder": "rtl",
                    "autoDewarp": false
                },
                "documentOverrides": {
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa": {
                        "layoutMode": "force-two-page",
                        "lastUsedAtMs": 1_700_000_000_000.0
                    }
                }
            }),
        );

        // Synthetic Stable assistant/providers.json with secrets that must be stripped.
        write_json(
            &stable.join("assistant/providers.json"),
            &json!({
                "version": 1,
                "instances": [
                    {
                        "id": "codex",
                        "driver": "codex",
                        "displayName": "Codex",
                        "enabled": true
                    },
                    {
                        "id": "work-claude",
                        "driver": "claude",
                        "displayName": "Work Claude",
                        "accentColor": "#336699",
                        "enabled": true,
                        "homePath": "~/.claude-work",
                        "launchArgs": "--secret-token=xyz",
                        "launchArgsSecret": true,
                        "launchArgsEncrypted": "BASE64_ENCRYPTED_ARGS",
                        "environment": [
                            {"name": "PLAIN_VAR", "secret": false, "value": "visible"},
                            {"name": "API_KEY", "secret": true, "value": "leak", "encrypted": "BASE64_SECRET"}
                        ],
                        "customModels": [{"slug": "claude-custom", "name": "Custom"}],
                        "hiddenModels": ["old-model"]
                    }
                ]
            }),
        );

        // Excluded files that must never be copied.
        fs::create_dir_all(stable.join("agent-mcp")).unwrap();
        fs::write(stable.join("agent-mcp/bearer-token"), "a".repeat(64)).unwrap();
        write_json(&stable.join("update-health.json"), &json!({"version": 1}));
        write_json(
            &stable.join("workspace-checkpoint.json"),
            &json!({"version": 1}),
        );

        let sync = run_sync(&stable, &next);
        assert_eq!(
            sync.copied,
            vec![
                Part::Settings,
                Part::RecentFiles,
                Part::ScanCleanup,
                Part::AssistantProviders
            ]
        );
        assert!(!sync.ocr_pending);

        // Verify copied settings and exclusions.
        let next_settings = read_json(&next.join("settings.json"));
        assert_eq!(next_settings["locale"], "de");
        assert_eq!(next_settings["theme"], "dark");
        assert_eq!(next_settings["defaultAnnotationColor"], "#1a2b3c");
        assert_eq!(
            next_settings["annotationStyles"]["highlightColor"],
            "#ff00aa"
        );
        assert_eq!(next_settings["annotationStyles"]["inkThickness"], 3.5);
        assert!(next_settings["annotationStyles"].get("noteColor").is_none());
        assert_eq!(next_settings["authorName"], "Ada Lovelace");
        assert_eq!(next_settings["assistantPanelEnabled"], true);
        for excluded in [
            "agentMcpEnabled",
            "updateChannel",
            "skippedUpdateVersion",
            "clientDiagnosticsPreference",
            "usageCountEnabled",
            "usageCountLastSentDay",
            "suppressDefaultViewerPrompt",
            "unknownFutureKey",
        ] {
            assert!(
                next_settings.get(excluded).is_none(),
                "{excluded} must not be copied"
            );
        }

        // Verify recent file + readingView copied.
        let next_recent = read_json(&next.join("recentFiles.json"));
        let files = next_recent["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["originalPath"], book.to_string_lossy().as_ref());
        assert_eq!(files[0]["readingView"]["currentPage"], 3);

        // Verify scan cleanup copied general choices only, no documentOverrides.
        let next_scan = read_json(&next.join("scan-cleanup-settings.json"));
        assert_eq!(next_scan["settings"]["binarization"], "sauvola");
        assert_eq!(next_scan["settings"]["readingOrder"], "rtl");
        assert_eq!(next_scan["documentOverrides"], json!({}));

        // Verify assistant providers copied without any secret blobs/values.
        let next_providers = read_json(&next.join("assistant/providers.json"));
        let instances = next_providers["instances"].as_array().unwrap();
        assert_eq!(
            instances.len(),
            1,
            "untouched default codex slot is skipped"
        );
        let work = &instances[0];
        assert_eq!(work["id"], "work-claude");
        assert_eq!(work["homePath"], "~/.claude-work");
        assert_eq!(work["accentColor"], "#336699");
        assert_eq!(work["launchArgsSecret"], true);
        assert!(work.get("launchArgs").is_none());
        assert!(work.get("launchArgsEncrypted").is_none());
        assert_eq!(
            work["environment"],
            json!([
                {"name": "PLAIN_VAR", "secret": false, "value": "visible"},
                {"name": "API_KEY", "secret": true, "needsReauthorization": true}
            ])
        );

        // Verify excluded files do not exist in Next.
        assert!(!next.join("agent-mcp").exists());
        assert!(!next.join("update-health.json").exists());
        assert!(!next.join("workspace-checkpoint.json").exists());

        // Verify Next's real loaders cleanly decode the imported files.
        let loaded_settings = crate::shell::settings::Settings::load(Some(&next));
        assert!(loaded_settings.active.dark);
        assert_eq!(loaded_settings.active.author_name, "Ada Lovelace");
        assert_eq!(loaded_settings.active.default_annotation_color, "#1a2b3c");
        assert!(loaded_settings.active.assistant);
        assert!(!loaded_settings.active.agent_mcp);

        let loaded_recent = crate::workspace::recent::Recent::load(Some(&next), true).unwrap();
        assert_eq!(loaded_recent.entries().len(), 1);
        let view = crate::workspace::recent::Recent::view(loaded_recent.entries(), &book).unwrap();
        assert_eq!(view.current_page, 3);

        let loaded_scan = crate::scan::preferences::load(&next, now_ms() as f64).unwrap();
        assert_eq!(
            loaded_scan.preferences.binarization,
            crate::scan::settings::Binarization::Sauvola
        );
        assert_eq!(
            loaded_scan.preferences.reading_order,
            crate::scan::settings::ReadingOrder::Rtl
        );
        assert!(loaded_scan.preferences.page_overrides.is_empty());

        let crate::assistant::providers::Load::Ok(loaded_providers) =
            crate::assistant::providers::load(&next)
        else {
            panic!("imported providers.json must load cleanly");
        };
        let work_loaded = loaded_providers
            .iter()
            .find(|inst| inst.id == "work-claude")
            .expect("work-claude imported");
        assert!(work_loaded.launch_args_secret);
        assert!(work_loaded.launch_args.is_none());
        assert!(!work_loaded.launch_args_blob);
        assert_eq!(work_loaded.environment.len(), 2);
        assert_eq!(work_loaded.environment[1].name, "API_KEY");
        assert!(work_loaded.environment[1].secret);
        assert!(work_loaded.environment[1].value.is_none());
        assert!(work_loaded.environment[1].legacy_blob);

        // An imported secret whose value was not carried over must block prepare() with
        // Reauthorize, whereas an intentionally blank secret does not block.
        let secrets = crate::assistant::secrets::Store::open(
            &next,
            Box::new(crate::assistant::secrets::double::Memory::new()),
        );
        let shell = crate::assistant::shell_environment::ShellEnvironment::new(Vec::new());
        assert_eq!(
            crate::assistant::providers::prepare(work_loaded, &secrets, &shell, &next)
                .err()
                .expect("untransferred secret launch args must block launch"),
            crate::assistant::providers::Blocked::SecretArguments
        );
        let mut env_only = work_loaded.clone();
        env_only.launch_args_secret = false;
        assert_eq!(
            crate::assistant::providers::prepare(&env_only, &secrets, &shell, &next)
                .err()
                .expect("untransferred env secret must block launch"),
            crate::assistant::providers::Blocked::Reauthorize("API_KEY".into())
        );

        let blank_dir = tempfile::tempdir().unwrap();
        let blank_stable = blank_dir.path().join("EVB Viewer");
        let blank_next = blank_dir.path().join("EVB Viewer Next");
        write_json(
            &blank_stable.join("assistant/providers.json"),
            &json!({
                "version": 1,
                "instances": [{
                    "id": "blank-secret-codex",
                    "driver": "codex",
                    "displayName": "Blank Secret",
                    "enabled": true,
                    "environment": [{ "name": "OPTIONAL_KEY", "secret": true }]
                }]
            }),
        );
        assert_eq!(
            run_sync(&blank_stable, &blank_next).copied,
            vec![Part::AssistantProviders]
        );
        let crate::assistant::providers::Load::Ok(blank_loaded) =
            crate::assistant::providers::load(&blank_next)
        else {
            panic!("blank-secret providers.json must load cleanly");
        };
        let blank_inst = blank_loaded
            .iter()
            .find(|inst| inst.id == "blank-secret-codex")
            .expect("blank-secret-codex imported");
        assert!(!blank_inst.environment[0].legacy_blob);
        assert_ne!(
            crate::assistant::providers::prepare(blank_inst, &secrets, &shell, &blank_next).err(),
            Some(crate::assistant::providers::Blocked::Reauthorize(
                "OPTIONAL_KEY".into()
            ))
        );
    }

    #[test]
    fn next_user_values_always_win_and_only_missing_items_are_filled() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");

        // Pre-existing Next profile with user-chosen values.
        write_json(
            &next.join("settings.json"),
            &json!({
                "version": 2,
                "theme": "light",
                "authorName": "Next User",
                "annotationStyles": { "highlightColor": "#00ff00" }
            }),
        );
        write_json(
            &next.join("assistant/providers.json"),
            &json!({
                "version": 1,
                "instances": [{
                    "id": "work-claude",
                    "driver": "claude",
                    "displayName": "Next Claude",
                    "enabled": true
                }]
            }),
        );
        write_json(
            &next.join("scan-cleanup-settings.json"),
            &json!({
                "schemaVersion": 2,
                "settings": { "binarization": "otsu" },
                "documentOverrides": {
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb": {
                        "layoutMode": "force-single",
                        "lastUsedAtMs": 1_700_000_000_000.0
                    }
                }
            }),
        );

        // Stable has conflicting values plus additional unset keys.
        write_json(
            &stable.join("settings.json"),
            &json!({
                "version": 2,
                "theme": "dark",
                "locale": "fr",
                "authorName": "Stable User",
                "annotationStyles": {
                    "highlightColor": "#ff0000",
                    "inkThickness": 5.0
                }
            }),
        );
        write_json(
            &stable.join("assistant/providers.json"),
            &json!({
                "version": 1,
                "instances": [
                    {"id": "work-claude", "driver": "claude", "displayName": "Stable Claude", "enabled": false},
                    {"id": "pi-local", "driver": "pi", "displayName": "Local Pi", "enabled": true}
                ]
            }),
        );
        write_json(
            &stable.join("scan-cleanup-settings.json"),
            &json!({
                "schemaVersion": 2,
                "settings": { "binarization": "wolf", "readingOrder": "rtl" },
                "documentOverrides": {}
            }),
        );

        let sync = run_sync(&stable, &next);
        assert_eq!(
            sync.copied,
            vec![Part::Settings, Part::ScanCleanup, Part::AssistantProviders]
        );

        let next_settings = read_json(&next.join("settings.json"));
        assert_eq!(next_settings["theme"], "light", "Next theme must win");
        assert_eq!(
            next_settings["authorName"], "Next User",
            "Next author must win"
        );
        assert_eq!(
            next_settings["annotationStyles"]["highlightColor"], "#00ff00",
            "Next highlightColor must win"
        );
        assert_eq!(
            next_settings["locale"], "fr",
            "missing locale filled from Stable"
        );
        assert_eq!(
            next_settings["annotationStyles"]["inkThickness"], 5.0,
            "missing subkey filled from Stable"
        );

        let next_providers = read_json(&next.join("assistant/providers.json"));
        let instances = next_providers["instances"].as_array().unwrap();
        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0]["displayName"], "Next Claude");
        assert_eq!(instances[1]["id"], "pi-local");

        let next_scan = read_json(&next.join("scan-cleanup-settings.json"));
        assert_eq!(next_scan["settings"]["binarization"], "otsu");
        assert_eq!(next_scan["settings"]["readingOrder"], "rtl");
        assert!(
            next_scan["documentOverrides"]
                .as_object()
                .unwrap()
                .contains_key("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn recent_files_keep_next_first_and_every_stable_entry_even_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        let docs = dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();

        let next_doc = docs.join("next-open.pdf");
        let stable_newer = docs.join("stable-newer.pdf");
        let stable_older = docs.join("stable-older.pdf");
        let missing_local = docs.join("deleted.pdf");
        for p in [&next_doc, &stable_newer, &stable_older] {
            fs::write(p, b"%PDF-1.4\n").unwrap();
        }
        #[cfg(windows)]
        let absent_disk = PathBuf::from(r"Z:\Books\offline.pdf");
        #[cfg(not(windows))]
        let absent_disk = PathBuf::from("/Volumes/evb-absent-disk/Books/offline.pdf");

        write_json(
            &next.join("recentFiles.json"),
            &json!({
                "version": 1,
                "files": [{
                    "originalPath": next_doc.to_string_lossy(),
                    "backend": "electron",
                    "fileName": "next-open.pdf",
                    "timestamp": 100,
                    "fileSize": 9
                }]
            }),
        );
        write_json(
            &stable.join("recentFiles.json"),
            &json!({
                "version": 1,
                "files": [
                    {
                        "originalPath": next_doc.to_string_lossy(),
                        "backend": "electron",
                        "fileName": "next-open.pdf",
                        "timestamp": 500,
                        "fileSize": 9,
                        "readingView": sample_reading_view(4, 10)
                    },
                    {
                        "originalPath": stable_older.to_string_lossy(),
                        "backend": "electron",
                        "fileName": "stable-older.pdf",
                        "timestamp": 200,
                        "fileSize": 9
                    },
                    {
                        "originalPath": stable_newer.to_string_lossy(),
                        "backend": "electron",
                        "fileName": "stable-newer.pdf",
                        "timestamp": 900,
                        "fileSize": 9,
                        "readingView": sample_reading_view(2, 5)
                    },
                    {
                        "originalPath": missing_local.to_string_lossy(),
                        "backend": "electron",
                        "fileName": "deleted.pdf",
                        "timestamp": 950,
                        "fileSize": 9
                    },
                    {
                        "originalPath": absent_disk.to_string_lossy(),
                        "backend": "electron",
                        "fileName": "offline.pdf",
                        "timestamp": 800,
                        "fileSize": 9,
                        "readingView": sample_reading_view(7, 20)
                    }
                ]
            }),
        );

        let sync = run_sync(&stable, &next);
        assert_eq!(sync.copied, vec![Part::RecentFiles]);

        let merged = read_json(&next.join("recentFiles.json"));
        let files = merged["files"].as_array().unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|f| f["fileName"].as_str().unwrap())
            .collect();
        // Next entry stays first (even though timestamp 100 < 900), followed by Stable newest-first;
        // missing files stay listed, as in Stable, without a probe before the first window.
        assert_eq!(
            names,
            vec![
                "next-open.pdf",
                "deleted.pdf",
                "stable-newer.pdf",
                "offline.pdf",
                "stable-older.pdf"
            ]
        );
        // Matching Next entry filled its missing readingView from Stable.
        assert_eq!(files[0]["readingView"]["currentPage"], 4);
        assert_eq!(files[2]["readingView"]["currentPage"], 2);
        assert_eq!(files[3]["readingView"]["currentPage"], 7);
    }

    #[test]
    fn second_start_is_idempotent_and_copies_nothing_twice() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");

        write_json(
            &stable.join("settings.json"),
            &json!({"version": 2, "theme": "dark"}),
        );

        let first = run_sync(&stable, &next);
        assert_eq!(first.copied, vec![Part::Settings]);
        assert_eq!(read_json(&next.join("settings.json"))["theme"], "dark");

        // User changes Next back to light, and Stable gains a new preference.
        write_json(
            &next.join("settings.json"),
            &json!({"version": 2, "theme": "light"}),
        );
        write_json(
            &stable.join("settings.json"),
            &json!({"version": 2, "theme": "dark", "locale": "de"}),
        );

        let second = run_sync(&stable, &next);
        assert!(second.copied.is_empty());
        assert!(!second.ocr_pending);
        let after = read_json(&next.join("settings.json"));
        assert_eq!(after["theme"], "light");
        assert!(
            after.get("locale").is_none(),
            "second start must not re-import"
        );
    }

    #[test]
    fn stable_profile_is_never_modified_and_symlinks_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        fs::create_dir_all(&stable).unwrap();

        let real_outside = dir.path().join("outside-settings.json");
        write_json(&real_outside, &json!({"version": 2, "theme": "dark"}));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_outside, stable.join("settings.json")).unwrap();

        let valid_recent = json!({"version": 1, "files": []});
        let recent_path = stable.join("recentFiles.json");
        write_json(&recent_path, &valid_recent);
        let before_bytes = fs::read(&recent_path).unwrap();

        let outcome = run_sync(&stable, &next);
        assert!(outcome.copied.is_empty());
        #[cfg(unix)]
        assert!(
            !next.join("settings.json").exists(),
            "symlinked Stable settings.json must not be followed"
        );
        assert_eq!(fs::read(&recent_path).unwrap(), before_bytes);
        // No temp/lock/journal files created inside Stable.
        let stable_names: Vec<_> = fs::read_dir(&stable)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            stable_names
                .iter()
                .all(|n| !n.contains(".tmp") && !n.contains("lock"))
        );
    }

    #[test]
    fn missing_newer_and_damaged_parts_are_done_while_retryable_errors_retry_up_to_three_times() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        fs::create_dir_all(&stable).unwrap();

        // Newer version settings + corrupt scan-cleanup + valid providers.
        write_json(
            &stable.join("settings.json"),
            &json!({"version": 99, "theme": "dark"}),
        );
        fs::write(
            stable.join("scan-cleanup-settings.json"),
            b"{not valid json",
        )
        .unwrap();
        write_json(
            &stable.join("assistant/providers.json"),
            &json!({
                "version": 1,
                "instances": [{"id": "pi-1", "driver": "pi", "displayName": "Pi", "enabled": true}]
            }),
        );

        let outcome = run_sync(&stable, &next);
        assert_eq!(outcome.copied, vec![Part::AssistantProviders]);
        let MarkerLoad::Ready(marker) = load_marker(&next).unwrap() else {
            panic!("expected ready marker");
        };
        assert_eq!(marker.parts[&Part::Settings].status, PartStatus::Done);
        assert_eq!(marker.parts[&Part::ScanCleanup].status, PartStatus::Done);
        assert_eq!(marker.parts[&Part::RecentFiles].status, PartStatus::Done);
        assert_eq!(
            marker.parts[&Part::AssistantProviders].status,
            PartStatus::Done
        );

        // Retry cap: 1st and 2nd transient failure stay Retry; 3rd becomes Done.
        let mut retry_marker = Marker::new();
        retry_marker.record_retry(Part::OcrModels, false);
        assert_eq!(
            retry_marker.parts[&Part::OcrModels].status,
            PartStatus::Retry
        );
        assert_eq!(retry_marker.parts[&Part::OcrModels].attempts, 1);
        retry_marker.record_retry(Part::OcrModels, false);
        assert_eq!(
            retry_marker.parts[&Part::OcrModels].status,
            PartStatus::Retry
        );
        assert_eq!(retry_marker.parts[&Part::OcrModels].attempts, 2);
        retry_marker.record_retry(Part::OcrModels, false);
        assert_eq!(
            retry_marker.parts[&Part::OcrModels].status,
            PartStatus::Done
        );
        assert_eq!(retry_marker.parts[&Part::OcrModels].attempts, 3);
        assert!(retry_marker.part_finished(Part::OcrModels));
    }

    #[test]
    fn ocr_models_verify_sha256_respect_free_space_and_skip_corrupt_or_existing() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        let stable_tess = stable.join("tessdata");
        let next_tess = next.join("tessdata");
        fs::create_dir_all(&stable_tess).unwrap();
        fs::create_dir_all(&next_tess).unwrap();

        let good_bytes = vec![0x42u8; 4096];
        let good_sha = sha256_hex(&good_bytes);
        let corrupt_bytes = vec![0x11u8; 4096];
        let existing_bytes = vec![0x99u8; 4096];

        fs::write(stable_tess.join("eng.traineddata"), &good_bytes).unwrap();
        fs::write(stable_tess.join("deu.traineddata"), &corrupt_bytes).unwrap();
        fs::write(stable_tess.join("fra.traineddata"), &good_bytes).unwrap();
        fs::write(stable_tess.join("unknown.traineddata"), &good_bytes).unwrap();
        // Existing Next model must not be overwritten.
        fs::write(next_tess.join("fra.traineddata"), &existing_bytes).unwrap();

        let lookup = |code: &str| match code {
            "eng" | "deu" | "fra" => Some((good_bytes.len() as u64, good_sha.clone())),
            _ => None,
        };

        let abandoned =
            next_tess.join("eng.traineddata.00000000-0000-4000-8000-000000000000.import.tmp");
        let unrelated = next_tess.join("keep.user.tmp");
        let unknown =
            next_tess.join("unknown.traineddata.00000000-0000-4000-8000-000000000000.import.tmp");
        fs::write(&abandoned, b"partial").unwrap();
        fs::write(&unrelated, b"other").unwrap();
        fs::write(&unknown, b"unknown").unwrap();
        // Low disk space skips copy and returns Retry without writing anything.
        let low_space = import_ocr_models_with_pins(&stable, &next, &|_| Ok(1024), lookup);
        assert_eq!(low_space, StepResult::Retry { copied: false });
        assert!(!next_tess.join("eng.traineddata").exists());
        assert!(
            !abandoned.exists(),
            "an interrupted import must not accumulate partial files"
        );
        assert_eq!(fs::read(&unrelated).unwrap(), b"other");
        assert_eq!(fs::read(&unknown).unwrap(), b"unknown");
        fs::remove_file(&unrelated).unwrap();
        fs::remove_file(&unknown).unwrap();

        // Sufficient space copies only verified `eng`, skips corrupt `deu`, keeps existing `fra`, ignores `unknown`.
        let ok = import_ocr_models_with_pins(
            &stable,
            &next,
            &|_| Ok(OCR_FREE_HEADROOM_BYTES + 10_000_000),
            lookup,
        );
        assert_eq!(ok, StepResult::Done { copied: true });
        assert_eq!(
            fs::read(next_tess.join("eng.traineddata")).unwrap(),
            good_bytes
        );
        assert!(!next_tess.join("deu.traineddata").exists());
        assert_eq!(
            fs::read(next_tess.join("fra.traineddata")).unwrap(),
            existing_bytes
        );
        assert!(!next_tess.join("unknown.traineddata").exists());
        // No leftover temp files.
        let leftover: Vec<_> = fs::read_dir(&next_tess)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftover.is_empty());

        // Background OCR runner updates marker and combines with sync parts into one summary.
        let bg_dir = tempfile::tempdir().unwrap();
        let bg_stable = bg_dir.path().join("EVB Viewer");
        let bg_next = bg_dir.path().join("EVB Viewer Next");
        fs::create_dir_all(bg_stable.join("tessdata")).unwrap();
        write_json(
            &bg_stable.join("settings.json"),
            &json!({"version": 2, "theme": "dark"}),
        );
        let sync = run_sync(&bg_stable, &bg_next);
        assert_eq!(sync.copied, vec![Part::Settings]);
        assert!(sync.ocr_pending);
        let summary = run_ocr_background(&bg_stable, &bg_next, sync.copied);
        assert!(!summary.is_empty());
        assert_eq!(summary.copied, vec![Part::Settings]);
        // Second start skips OCR cleanly too.
        let second = run_sync(&bg_stable, &bg_next);
        assert!(!second.ocr_pending);
        assert!(second.copied.is_empty());
        let empty = run_ocr_background_with_space(&bg_stable, &bg_next, Vec::new(), |_| Ok(0));
        assert!(empty.is_empty());
    }

    #[test]
    fn only_complete_ocr_models_the_profile_lacks_are_moved() {
        let dir = tempfile::tempdir().unwrap();
        let (from, profile) = (dir.path().join("moved"), dir.path().join("EVB Viewer"));
        let good = vec![0x42u8; 4096];
        let pin = sha256_hex(&good);
        for (name, bytes) in [
            ("eng.traineddata", good.clone()),
            ("deu.traineddata", vec![0x11; 4096]),
            ("fra.traineddata", good.clone()),
            ("unknown.traineddata", good.clone()),
        ] {
            fsio::write_atomic(&from.join("tessdata").join(name), &bytes).unwrap();
        }
        let own = profile.join("tessdata").join("fra.traineddata");
        fsio::write_atomic(&own, b"own").unwrap();
        for _ in 0..2 {
            move_ocr_models_with_pins(&from, &profile, |code| {
                (code != "unknown").then(|| (good.len() as u64, pin.clone()))
            })
            .unwrap();
            let mut moved = fsio::list(&profile.join("tessdata")).unwrap();
            moved.sort();
            assert_eq!(moved, ["eng.traineddata", "fra.traineddata"]);
            assert_eq!(fs::read(&own).unwrap(), b"own");
            let mut kept = fsio::list(&from.join("tessdata")).unwrap();
            kept.sort();
            assert_eq!(
                kept,
                ["deu.traineddata", "fra.traineddata", "unknown.traineddata"]
            );
        }
    }

    #[test]
    fn startup_import_timing_on_normal_and_large_synthetic_profiles() {
        // Normal synthetic profile: typical settings, 5 recent files, 2 providers, 1 scan config.
        let normal_dir = tempfile::tempdir().unwrap();
        let stable_normal = normal_dir.path().join("EVB Viewer");
        let next_normal = normal_dir.path().join("EVB Viewer Next");
        let docs = normal_dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let mut normal_files = Vec::new();
        for i in 0..5 {
            let p = docs.join(format!("doc-{i}.pdf"));
            fs::write(&p, b"%PDF-1.4\n").unwrap();
            normal_files.push(json!({
                "originalPath": p.to_string_lossy(),
                "backend": "electron",
                "fileName": format!("doc-{i}.pdf"),
                "timestamp": 1_700_000_000_000i64 + i,
                "fileSize": 9,
                "readingView": sample_reading_view(1, 5),
            }));
        }
        write_json(
            &stable_normal.join("settings.json"),
            &json!({"version": 2, "theme": "dark", "locale": "de", "authorName": "Reader"}),
        );
        write_json(
            &stable_normal.join("recentFiles.json"),
            &json!({"version": 1, "files": normal_files}),
        );
        write_json(
            &stable_normal.join("scan-cleanup-settings.json"),
            &json!({"schemaVersion": 2, "settings": {"binarization": "sauvola"}, "documentOverrides": {}}),
        );
        write_json(
            &stable_normal.join("assistant/providers.json"),
            &json!({"version": 1, "instances": [{"id": "pi-1", "driver": "pi", "displayName": "Pi", "enabled": true}]}),
        );

        let t0 = Instant::now();
        let out_normal = run_sync(&stable_normal, &next_normal);
        let normal_elapsed = t0.elapsed();
        assert_eq!(out_normal.copied.len(), 4);

        let t_second = Instant::now();
        let second = run_sync(&stable_normal, &next_normal);
        let second_elapsed = t_second.elapsed();
        assert!(second.copied.is_empty());

        // Large synthetic profile: 200 recent entries, 50 scan doc overrides, 25 providers with 20 env vars each.
        let large_dir = tempfile::tempdir().unwrap();
        let stable_large = large_dir.path().join("EVB Viewer");
        let next_large = large_dir.path().join("EVB Viewer Next");
        let large_docs = large_dir.path().join("docs");
        fs::create_dir_all(&large_docs).unwrap();
        let mut large_files = Vec::new();
        for i in 0..200 {
            let p = large_docs.join(format!("book-{i:03}.pdf"));
            if i < 20 {
                fs::write(&p, b"%PDF-1.4\n").unwrap();
            }
            large_files.push(json!({
                "originalPath": p.to_string_lossy(),
                "backend": "electron",
                "fileName": format!("book-{i:03}.pdf"),
                "timestamp": 1_700_000_000_000i64 + i,
                "fileSize": 1024,
                "readingView": sample_reading_view(1, 100),
            }));
        }
        let mut doc_overrides = Map::new();
        for i in 0..50 {
            doc_overrides.insert(
                format!("{i:064x}"),
                json!({"layoutMode": "force-two-page", "lastUsedAtMs": 1_700_000_000_000.0}),
            );
        }
        let instances: Vec<Value> = (0..25)
            .map(|i| {
                let env: Vec<Value> = (0..20)
                    .map(|j| json!({"name": format!("VAR_{j}"), "secret": j % 2 == 0, "value": "v", "encrypted": "enc"}))
                    .collect();
                json!({
                    "id": format!("acct-{i}"),
                    "driver": "claude",
                    "displayName": format!("Account {i}"),
                    "enabled": true,
                    "environment": env
                })
            })
            .collect();
        write_json(
            &stable_large.join("settings.json"),
            &json!({"version": 2, "theme": "dark", "locale": "de", "defaultAnnotationColor": "#112233", "authorName": "Reader"}),
        );
        write_json(
            &stable_large.join("recentFiles.json"),
            &json!({"version": 1, "files": large_files}),
        );
        write_json(
            &stable_large.join("scan-cleanup-settings.json"),
            &json!({"schemaVersion": 2, "settings": {"binarization": "wolf", "readingOrder": "rtl"}, "documentOverrides": doc_overrides}),
        );
        write_json(
            &stable_large.join("assistant/providers.json"),
            &json!({"version": 1, "instances": instances}),
        );

        let t1 = Instant::now();
        let out_large = run_sync(&stable_large, &next_large);
        let large_elapsed = t1.elapsed();
        assert_eq!(out_large.copied.len(), 4);

        println!(
            "stable_import timings: normal={normal_elapsed:?}, large={large_elapsed:?}, second_start={second_elapsed:?}"
        );
    }

    #[test]
    fn concurrent_change_detection_and_platform_stable_profile_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, br#"{"version":2,"theme":"dark"}"#).unwrap();
        let meta = fs::symlink_metadata(&file).unwrap();
        let stamp_a = FileStamp::from_meta(&meta);
        fs::write(&file, br#"{"version":2,"theme":"dark","locale":"de"}"#).unwrap();
        let meta_b = fs::symlink_metadata(&file).unwrap();
        let stamp_b = FileStamp::from_meta(&meta_b);
        assert_ne!(stamp_a, stamp_b, "size change must alter FileStamp");

        // Unmodified file reads cleanly; directory at file path is Unsupported (terminal).
        assert!(matches!(
            read_stable_file(&file, MAX_JSON_BYTES),
            ReadStable::Ok(_)
        ));
        assert!(matches!(
            read_stable_file(dir.path(), MAX_JSON_BYTES),
            ReadStable::Unsupported
        ));

        // Synthetic platform environment resolves `<base>/EVB Viewer`.
        let fake_home = dir.path().join("home");
        let env = guard::Environment {
            home: Some(fake_home.clone()),
            var: |_| None,
            temp: dir.path().to_path_buf(),
        };
        let resolved = guard::stable_user_data(&env).expect("stable profile resolved");
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("EVB Viewer")
        );
        assert!(resolved.starts_with(&fake_home));
    }

    #[test]
    fn format_summary_names_only_copied_parts_in_english_and_german() {
        use crate::shell::catalog::{Strings, language};

        let en = Strings::new(language("en"));
        let de = Strings::new(language("de"));

        assert!(format_summary(&ImportSummary::default(), &en).is_none());

        let subset = ImportSummary {
            copied: vec![Part::Settings, Part::OcrModels, Part::Settings],
        };
        let (en_title, en_desc) = format_summary(&subset, &en).unwrap();
        assert_eq!(en_title, "Copied from EVB Viewer");
        assert_eq!(en_desc, "Copied: settings, OCR models.");

        let (de_title, de_desc) = format_summary(&subset, &de).unwrap();
        assert_eq!(de_title, "Aus EVB Viewer kopiert");
        assert_eq!(de_desc, "Übernommen: Einstellungen, OCR-Modelle.");

        let all = ImportSummary {
            copied: Part::ALL.to_vec(),
        };
        let (_, all_en) = format_summary(&all, &en).unwrap();
        assert!(all_en.contains("settings"));
        assert!(all_en.contains("recent files"));
        assert!(all_en.contains("scan cleanup"));
        assert!(all_en.contains("assistant accounts"));
        assert!(all_en.contains("OCR models"));
    }

    #[test]
    fn importer_leaves_unsupported_next_settings_and_future_receipts_untouched() {
        use crate::shell::settings::Settings;

        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        fs::create_dir_all(stable.join("tessdata")).unwrap();
        write_json(
            &stable.join("settings.json"),
            &json!({"version": 2, "theme": "dark", "locale": "de"}),
        );
        fs::write(stable.join("tessdata/eng.traineddata"), b"stub").unwrap();
        let quarantined_files = |profile: &Path| -> Vec<PathBuf> {
            fs::read_dir(profile)
                .unwrap()
                .filter_map(|entry| {
                    let path = entry.ok()?.path();
                    path.file_name()?
                        .to_string_lossy()
                        .starts_with("settings.json.")
                        .then_some(path)
                })
                .collect()
        };

        // 1. Newer numeric Next settings (v99): importer leaves exact bytes untouched;
        //    subsequent Settings::load still sees and quarantines the untouched v99 file.
        let next_v99 = dir.path().join("next-v99");
        fs::create_dir_all(&next_v99).unwrap();
        let v99_bytes = b"{\n  \"version\": 99,\n  \"futureFlag\": true\n}\n";
        fs::write(next_v99.join("settings.json"), v99_bytes).unwrap();
        let outcome = run_sync(&stable, &next_v99);
        assert!(outcome.copied.is_empty());
        assert_eq!(
            fs::read(next_v99.join("settings.json")).unwrap(),
            v99_bytes,
            "v99 settings file must remain byte-for-byte untouched by importer"
        );
        let _loaded = Settings::load(Some(&next_v99));
        let quarantined = quarantined_files(&next_v99);
        assert_eq!(
            quarantined.len(),
            1,
            "Settings::load must still quarantine the untouched v99 file"
        );
        assert_eq!(fs::read(&quarantined[0]).unwrap(), v99_bytes);

        // 2. A version that is no number in Next settings counts as the first one, as in Stable:
        //    the choices stay, and the importer adds the missing ones.
        let next_nonnum = dir.path().join("next-nonnumeric");
        fs::create_dir_all(&next_nonnum).unwrap();
        let nonnum_bytes = b"{\"version\":\"future\",\"theme\":\"light\"}\n";
        fs::write(next_nonnum.join("settings.json"), nonnum_bytes).unwrap();
        let outcome = run_sync(&stable, &next_nonnum);
        assert_eq!(outcome.copied, vec![Part::Settings]);
        let merged = read_json(&next_nonnum.join("settings.json"));
        assert_eq!(merged["theme"], "light");
        assert_eq!(merged["locale"], "de");
        let loaded = Settings::load(Some(&next_nonnum));
        assert!(!loaded.active.dark);
        assert!(quarantined_files(&next_nonnum).is_empty());

        // 3. Future import receipt (version 99): both sync and background OCR phases stop
        //    without modifying the receipt or importing settings/models.
        let next_future_receipt = dir.path().join("next-future-receipt");
        fs::create_dir_all(&next_future_receipt).unwrap();
        let receipt_bytes = b"{\"version\":99,\"futureParts\":{\"x\":1}}\n";
        fs::write(next_future_receipt.join(MARKER_FILE), receipt_bytes).unwrap();
        let sync_outcome = run_sync(&stable, &next_future_receipt);
        assert!(sync_outcome.copied.is_empty());
        assert!(!sync_outcome.ocr_pending);
        assert!(!next_future_receipt.join("settings.json").exists());
        assert_eq!(
            fs::read(next_future_receipt.join(MARKER_FILE)).unwrap(),
            receipt_bytes,
            "sync import must leave future receipt bytes untouched"
        );
        let bg_summary =
            run_ocr_background_with_space(&stable, &next_future_receipt, vec![], |_| Ok(u64::MAX));
        assert!(bg_summary.copied.is_empty());
        assert!(!next_future_receipt.join("tessdata").exists());
        assert_eq!(
            fs::read(next_future_receipt.join(MARKER_FILE)).unwrap(),
            receipt_bytes,
            "background OCR import must leave future receipt bytes untouched"
        );

        // 4. Positive controls: missing, v1, and v2 with unknown extra keys still import cleanly.
        let next_supported = dir.path().join("next-supported");
        fs::create_dir_all(&next_supported).unwrap();
        write_json(
            &next_supported.join("settings.json"),
            &json!({"version": 1, "extraCustomKey": "keep"}),
        );
        let supported_outcome = run_sync(&stable, &next_supported);
        assert_eq!(supported_outcome.copied, vec![Part::Settings]);
        let merged = read_json(&next_supported.join("settings.json"));
        assert_eq!(merged["version"], 2);
        assert_eq!(merged["theme"], "dark");
        assert_eq!(merged["extraCustomKey"], "keep");
        let loaded = Settings::load(Some(&next_supported));
        assert!(quarantined_files(&next_supported).is_empty());
        assert!(loaded.active.dark);
    }

    #[test]
    fn retry_scan_import_after_full_disk_finishes_the_legacy_settings() {
        use crate::store::drill::testing as hooks;
        use scan::{preferences::*, settings::ReadingOrder::Rtl};
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        choose_order(from.path(), Rtl);
        let target = to.path().to_owned();
        hooks::on("manifest-temp-written", move || {
            for entry in fs::read_dir(&target)? {
                if entry?.file_name().to_string_lossy().starts_with(FILE_NAME) {
                    return Err(std::io::ErrorKind::StorageFull.into());
                }
            }
            Ok(())
        });
        let failed = import_scan_cleanup(from.path(), to.path());
        hooks::clear();
        assert!(matches!(failed, StepResult::Retry { .. }));
        assert!(!path(to.path()).exists());
        assert!(matches!(
            import_scan_cleanup(from.path(), to.path()),
            StepResult::Done { copied: true }
        ));
        assert_eq!(
            read_json(&path(to.path()))["settings"]["readingOrder"],
            "rtl"
        );
        assert_eq!(load(to.path(), 1.).unwrap().preferences.reading_order, Rtl);
    }

    #[test]
    fn invalid_target_order_is_preserved_without_claiming_success() {
        use scan::{preferences::*, settings::ReadingOrder::Rtl};
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        choose_order(from.path(), Rtl);
        let record = to.path().join(ORDER_FILE);
        fs::write(&record, b"{}").unwrap();
        assert!(matches!(
            import_scan_cleanup(from.path(), to.path()),
            StepResult::Refused
        ));
        assert_eq!(fs::read(&record).unwrap(), b"{}");
    }

    #[test]
    fn importing_scan_binarization_preserves_legacy_alignment_and_explicit_v2_choices() {
        use crate::scan::settings::{Alignment, Binarization};

        let dir = tempfile::tempdir().unwrap();

        // Donor 1: Stable with Wolf binarization (default alignment).
        let stable_wolf = dir.path().join("stable-wolf");
        fs::create_dir_all(&stable_wolf).unwrap();
        write_json(
            &scan::preferences::path(&stable_wolf),
            &json!({
                "schemaVersion": 2,
                "settings": { "binarization": "wolf", "readingOrder": "auto" },
                "documentOverrides": {},
            }),
        );

        // 1. Next v1 with legacy top-center (which means Ink) + unrelated field:
        //    importing Wolf upgrades schema to 2 while keeping decoded alignment as Ink.
        let next_v1_top = dir.path().join("next-v1-top");
        fs::create_dir_all(&next_v1_top).unwrap();
        write_json(
            &scan::preferences::path(&next_v1_top),
            &json!({
                "schemaVersion": 1,
                "settings": { "pageAlignment": "top-center", "thickness": 2 },
                "documentOverrides": {},
            }),
        );
        let outcome = run_sync(&stable_wolf, &next_v1_top);
        assert_eq!(outcome.copied, vec![Part::ScanCleanup]);
        let decoded = scan::preferences::load(&next_v1_top, 1.0)
            .unwrap()
            .preferences;
        assert_eq!(decoded.binarization, Binarization::Wolf);
        assert_eq!(decoded.reading_order, scan::settings::ReadingOrder::Auto);
        assert_eq!(
            decoded.page_alignment,
            Alignment::Ink,
            "v1 legacy top-center must remain Ink after v1->v2 import write"
        );
        assert_eq!(decoded.thickness, 2);

        // 2. Next v1 with ABSENT pageAlignment + Stable v2 donor with explicit TopCenter:
        //    absent alignment stays absent before merge so donor TopCenter is imported.
        let stable_top = dir.path().join("stable-v2-top");
        fs::create_dir_all(&stable_top).unwrap();
        write_json(
            &scan::preferences::path(&stable_top),
            &json!({
                "schemaVersion": 2,
                "settings": { "pageAlignment": "top-center" },
                "documentOverrides": {},
            }),
        );
        let next_v1_absent = dir.path().join("next-v1-absent");
        fs::create_dir_all(&next_v1_absent).unwrap();
        write_json(
            &scan::preferences::path(&next_v1_absent),
            &json!({
                "schemaVersion": 1,
                "settings": { "thickness": 1 },
                "documentOverrides": {},
            }),
        );
        let outcome = run_sync(&stable_top, &next_v1_absent);
        assert_eq!(outcome.copied, vec![Part::ScanCleanup]);
        let decoded = scan::preferences::load(&next_v1_absent, 1.0)
            .unwrap()
            .preferences;
        assert_eq!(
            decoded.page_alignment,
            Alignment::TopCenter,
            "v1 file with absent pageAlignment must accept donor's explicit TopCenter"
        );
        assert_eq!(decoded.thickness, 1);

        // 3. Next v2 with explicit TopCenter + Stable Wolf: keeps TopCenter and copies Wolf.
        let next_v2_top = dir.path().join("next-v2-top");
        fs::create_dir_all(&next_v2_top).unwrap();
        write_json(
            &scan::preferences::path(&next_v2_top),
            &json!({
                "schemaVersion": 2,
                "settings": { "pageAlignment": "top-center" },
                "documentOverrides": {},
            }),
        );
        let outcome = run_sync(&stable_wolf, &next_v2_top);
        assert_eq!(outcome.copied, vec![Part::ScanCleanup]);
        let decoded = scan::preferences::load(&next_v2_top, 1.0)
            .unwrap()
            .preferences;
        assert_eq!(decoded.binarization, Binarization::Wolf);
        assert_eq!(decoded.page_alignment, Alignment::TopCenter);

        // 4. No-copy control: Next v1 already sets binarization -> file bytes stay untouched.
        let next_v1_nocopy = dir.path().join("next-v1-nocopy");
        fs::create_dir_all(&next_v1_nocopy).unwrap();
        let nocopy_bytes =
            b"{\"schemaVersion\":1,\"settings\":{\"pageAlignment\":\"top-center\",\"binarization\":\"sauvola\"}}\n";
        fs::write(scan::preferences::path(&next_v1_nocopy), nocopy_bytes).unwrap();
        let outcome = run_sync(&stable_wolf, &next_v1_nocopy);
        assert!(outcome.copied.is_empty());
        assert_eq!(
            fs::read(scan::preferences::path(&next_v1_nocopy)).unwrap(),
            nocopy_bytes,
            "no-copy import must leave v1 scan preferences bytes untouched"
        );

        // 5. Refused schema (v99): untouched.
        let next_v99 = dir.path().join("next-scan-v99");
        fs::create_dir_all(&next_v99).unwrap();
        let v99_bytes = b"{\"schemaVersion\":99,\"settings\":{}}\n";
        fs::write(scan::preferences::path(&next_v99), v99_bytes).unwrap();
        let outcome = run_sync(&stable_wolf, &next_v99);
        assert!(outcome.copied.is_empty());
        assert_eq!(
            fs::read(scan::preferences::path(&next_v99)).unwrap(),
            v99_bytes
        );
    }

    #[test]
    fn odd_values_in_stable_files_cost_only_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let (stable, next) = (dir.path().join("EVB Viewer"), dir.path().join("Next"));
        fs::create_dir_all(&stable).unwrap();
        let written = include_str!("../tests/fixtures/stable-0.1.637/settings.json.fixture");
        let odd = written.replacen("\"version\": 2", "\"version\": null", 1);
        assert_ne!(odd, written);
        fs::write(stable.join("settings.json"), odd).unwrap();
        let mut list = serde_json::from_str::<Value>(include_str!(
            "../tests/fixtures/stable-0.1.637/recentFiles.json.fixture"
        ))
        .unwrap();
        list.as_object_mut().unwrap().remove("version");
        for file in list["files"].as_array_mut().unwrap() {
            let path = dir.path().join(file["fileName"].as_str().unwrap());
            file["originalPath"] = path.to_str().unwrap().into();
        }
        list["files"][0]["fileSize"] = json!(-1);
        list["files"][1]["fileSize"] = json!(1.5);
        list["files"][1]["readingView"] = json!("text");
        write_json(&stable.join("recentFiles.json"), &list);
        let outcome = run_sync(&stable, &next);
        assert_eq!(outcome.copied, vec![Part::Settings, Part::RecentFiles]);
        let settings = read_json(&next.join("settings.json"));
        assert_eq!(settings["theme"], "dark");
        assert_eq!(settings["locale"], "de");
        let files = read_json(&next.join("recentFiles.json"))["files"].clone();
        let views = files.as_array().unwrap().iter();
        let views: Vec<_> = views.map(|file| file["readingView"].is_object()).collect();
        assert_eq!(views, [true, false, true]);
    }

    #[test]
    fn merge_profile_recovers_cut_01637_target_and_refuses_unsettleable_journal() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("next");
        let target = dir.path().join("stable");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&target).unwrap();
        write_json(
            &from.join("settings.json"),
            &json!({"version": 2, "theme": "light", "locale": "fr"}),
        );
        let target_settings = target.join("settings.json");
        let old = br#"{"version":2,"theme":"dark","authorName":"Stable Owner"}"#;
        let (backup, journal) =
            crate::store::replace::write_cut_01637_replace(&target_settings, old, b"{}");
        let merged = merge_profile(&from, &target).unwrap();
        assert!(merged.refused.is_empty());
        assert!(!journal.exists());
        assert!(!backup.exists());
        let result = read_json(&target_settings);
        assert_eq!(result["theme"], "dark", "recovered 0.1.637 value must win");
        assert_eq!(result["authorName"], "Stable Owner");
        assert_eq!(result["locale"], "fr");

        // Unsettleable journal on target: merge_profile returns Err and writes nothing.
        let blocked = dir.path().join("blocked");
        fs::create_dir_all(&blocked).unwrap();
        let blocked_settings = blocked.join("settings.json");
        let (backup, journal) =
            crate::store::replace::write_cut_01637_replace(&blocked_settings, old, b"{}");
        fs::remove_file(&backup).unwrap();
        let before = fs::read(&journal).unwrap();
        assert!(merge_profile(&from, &blocked).is_err());
        assert!(!blocked_settings.exists());
        assert_eq!(fs::read(&journal).unwrap(), before);
    }

    #[test]
    fn merge_profile_preserves_recent_annotation_colors() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let target = dir.path().join("target");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&target).unwrap();
        write_json(
            &from.join("settings.json"),
            &json!({
                "version": 2,
                "recentAnnotationColors": ["#22c55e", "#09a570"]
            }),
        );
        write_json(&target.join("settings.json"), &json!({"version": 2}));

        // 1. Copies recentAnnotationColors when the target lacks it.
        let first = merge_profile(&from, &target).unwrap();
        assert!(first.any && first.refused.is_empty());
        assert_eq!(
            read_json(&target.join("settings.json"))["recentAnnotationColors"],
            json!(["#22c55e", "#09a570"])
        );

        // 2. Repeating merge_profile changes nothing.
        let second = merge_profile(&from, &target).unwrap();
        assert!(!second.any && second.refused.is_empty());

        // 3. Existing target value wins when both profiles have recentAnnotationColors.
        let existing = dir.path().join("existing");
        fs::create_dir_all(&existing).unwrap();
        write_json(
            &existing.join("settings.json"),
            &json!({
                "version": 2,
                "recentAnnotationColors": ["#ef4444"]
            }),
        );
        let kept = merge_profile(&from, &existing).unwrap();
        assert!(!kept.any && kept.refused.is_empty());
        assert_eq!(
            read_json(&existing.join("settings.json"))["recentAnnotationColors"],
            json!(["#ef4444"])
        );
    }

    #[test]
    fn merge_profile_ignores_nightly_detections_and_does_not_copy_detection_file() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let target = dir.path().join("target");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&target).unwrap();
        let hash = |n: u32| format!("{n:064x}");

        // Source has a Nightly detection-only entry, a mixed choice+detection entry, a real choice
        // for hash(1), and its own separate scan-detections.json cache file.
        write_json(
            &scan::preferences::path(&from),
            &json!({
                "schemaVersion": 2,
                "settings": {},
                "documentOverrides": {
                    hash(1): {"lastUsedAtMs": 50.0, "layoutMode": "force-two-page"},
                    hash(2): {"lastUsedAtMs": 60.0, "pageDetection": "from-cache-only"},
                    hash(3): {
                        "lastUsedAtMs": 70.0,
                        "outputMode": "grayscale",
                        "pageDetection": "from-mixed",
                        "futureField": 7
                    }
                }
            }),
        );
        write_json(
            &scan::preferences::detections_path(&from),
            &json!({hash(4): {"data": "from-det", "lastUsedAtMs": 80.0}}),
        );
        // Target has a Nightly detection-only entry for hash(1) and its own separate detection file.
        write_json(
            &scan::preferences::path(&target),
            &json!({
                "schemaVersion": 2,
                "settings": {},
                "documentOverrides": {
                    hash(1): {"lastUsedAtMs": 90.0, "pageDetection": "target-cache-only"}
                }
            }),
        );
        let target_det = json!({hash(5): {"data": "target-det", "lastUsedAtMs": 95.0}});
        write_json(&scan::preferences::detections_path(&target), &target_det);

        let merged = merge_profile(&from, &target).unwrap();
        assert!(merged.any && merged.refused.is_empty());

        let result = read_json(&scan::preferences::path(&target));
        let overrides = result["documentOverrides"].as_object().unwrap();
        assert_eq!(overrides[&hash(1)]["layoutMode"], "force-two-page");
        assert!(overrides[&hash(1)].get("pageDetection").is_none());
        assert!(!overrides.contains_key(&hash(2)));
        assert_eq!(overrides[&hash(3)]["outputMode"], "grayscale");
        assert_eq!(overrides[&hash(3)]["futureField"], 7);
        assert!(overrides[&hash(3)].get("pageDetection").is_none());
        assert_eq!(
            read_json(&scan::preferences::detections_path(&target)),
            target_det
        );
    }

    #[test]
    fn merge_profile_saves_cleaned_target_even_when_no_new_choices_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let target = dir.path().join("target");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&target).unwrap();
        let hash = |n: u32| format!("{n:064x}");

        // Source has no new document choices (only an empty map, and hash(2) which target owns).
        write_json(
            &scan::preferences::path(&from),
            &json!({
                "schemaVersion": 2,
                "settings": {},
                "documentOverrides": {
                    hash(2): {"lastUsedAtMs": 10.0, "layoutMode": "force-two-page"}
                }
            }),
        );
        write_json(
            &scan::preferences::path(&target),
            &json!({
                "schemaVersion": 2,
                "settings": {},
                "documentOverrides": {
                    hash(1): {"lastUsedAtMs": 20.0, "pageDetection": "drop-me"},
                    hash(2): {
                        "lastUsedAtMs": 30.0,
                        "layoutMode": "force-single",
                        "pageDetection": "strip-me",
                        "futureField": "keep"
                    }
                }
            }),
        );

        let first = merge_profile(&from, &target).unwrap();
        assert!(!first.any && first.refused.is_empty());

        let cleaned = read_json(&scan::preferences::path(&target));
        let overrides = cleaned["documentOverrides"].as_object().unwrap();
        assert!(
            !overrides.contains_key(&hash(1)),
            "cache-only Nightly entry must be stripped and saved"
        );
        assert!(overrides[&hash(2)].get("pageDetection").is_none());
        assert_eq!(overrides[&hash(2)]["layoutMode"], "force-single");
        assert_eq!(overrides[&hash(2)]["futureField"], "keep");

        // Repeating the merge changes nothing.
        let bytes = fs::read(scan::preferences::path(&target)).unwrap();
        let second = merge_profile(&from, &target).unwrap();
        assert!(!second.any && second.refused.is_empty());
        assert_eq!(fs::read(scan::preferences::path(&target)).unwrap(), bytes);
    }
}
