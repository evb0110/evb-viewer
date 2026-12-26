//! The saved scan cleanup choices, `<profile>/scan-cleanup-settings.json` (schema 2): only the
//! reader's document-wide preferences, and per document, under the SHA-256 of its bytes, its pages'
//! own choices, margins, layout and output (`documentOverrides`), as the old app did, which kept 50
//! documents, 180 days. A write replaces only the entry of the document that changed. Any block,
//! setting or entry this app does not know stays in the file unchanged. Without a `documentOverrides`
//! object the old app drops the whole file, so one is always written. A file that cannot be read is
//! moved aside as `<file>.<ms>.corrupt` and the defaults are used, as at BASE.
use super::{
    findings::{MANUAL_SPLIT_MAX, MANUAL_SPLIT_MIN},
    settings::{
        Alignment, Binarization, Despeckle, Half, LayoutMode, MANUAL_SKEW_MAX_DEGREES,
        MANUAL_SKEW_MIN_DEGREES, MARGIN_MAX_MM, Margins, Options, OutputMode, PageOverride,
        ReadingOrder, Rect, ZonePolygon,
    },
};
use crate::{
    history::pages::PageMap,
    pilot_edit::{self, OpenedContent},
    store::{fsio, gate, witness},
};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub const FILE_NAME: &str = "scan-cleanup-settings.json";
const SCHEMA: u64 = 2;
/// Schema 1 predates the `ink` alignment: a stored `top-center` was that era's default.
const PRE_INK_SCHEMA: u64 = 1;

/// The old app's choices per document, under the SHA-256 of its bytes.
const DOCUMENTS: &str = "documentOverrides";
const DETECTION: &str = "pageDetection";
const UNREADABLE_OVERRIDES: &str = "unreadableOverrides";
const MAX_DETECTIONS: usize = 3;
/// More than this and the old app refuses the whole file. Only this number makes an entry go, never
/// its age: a clock that runs ahead once would make every other entry too old.
const MAX_DOCUMENTS: usize = 50;
/// The old app's limits for one entry.
pub const DOCUMENT_MAX_PAGES: usize = 20_000;
const PAGE_MAX_ZONES: usize = 256;
const ZONE_MAX_POINTS: usize = 64;
const BOUNDS_EPSILON: f64 = 1e-6;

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
    // Anything but an object holds no choice, and each choice has its default.
    Some(preferences(&value["settings"], schema == PRE_INK_SCHEMA))
}

/// Decodes a schema 1 or 2 preferences file, keeping what it does not know as it is.
fn decode(bytes: &[u8]) -> Option<Saved> {
    let preferences = decode_general(&serde_json::from_slice(bytes).ok()?)?;
    let mut other_blocks: Unknown = serde_json::from_slice(bytes).ok()?;
    other_blocks.remove("schemaVersion");
    let mut other_settings = other_blocks
        .remove("settings")
        .and_then(|settings| serde_json::from_str::<Unknown>(settings.get()).ok())
        .unwrap_or_default();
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

/// Any read, including a worker carrying choices through Save, can be the first
/// to discover damage. Only the first visible Cleanup panel for that profile
/// consumes the notice. Keep the UI lock separate from disk I/O.
static PENDING_RESETS: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());

pub fn take_reset(profile: &Path) -> bool {
    PENDING_RESETS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .remove(profile)
}

/// Reads the file. A missing file starts with defaults; a corrupt or unsupported file is moved
/// aside and defaults are used. Any other I/O error is returned so callers do not treat an
/// unreadable file as empty and overwrite saved preferences.
pub fn load(profile: &Path, now_ms: f64) -> std::io::Result<Saved> {
    // Moving a damaged file aside is a write, even for a read-only caller.
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    load_locked(profile, now_ms)
}

fn load_locked(profile: &Path, now_ms: f64) -> std::io::Result<Saved> {
    let file = path(profile);
    let Some(bytes) = crate::store::replace::read_recovered(&file, || std::fs::read(&file))? else {
        return Ok(Saved::default());
    };
    match decode(&bytes) {
        Some(saved) => Ok(saved),
        None => {
            let _write = gate::write()?;
            std::fs::rename(
                &file,
                PathBuf::from(format!("{}.{now_ms:.0}.corrupt", file.display())),
            )?;
            PENDING_RESETS
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(profile.to_owned());
            Ok(Saved::default())
        }
    }
}

/// Puts edits on top of `loaded`: whatever differs between `edited` and `base`, the choices the edits
/// began with. A choice taken back to its default is an edit too. The rest stays as `loaded` has it.
pub fn merge_edits(base: &Options, loaded: &Options, edited: &Options) -> Options {
    merge_edits_with_uncertain(base, &[], loaded, edited)
}

/// As `merge_edits`, also treating any field changed relative to `base` by an earlier uncertain
/// write (one whose replacement succeeded before its directory flush failed) as explicitly owed by
/// this document, so undoing back to `base` replaces the unconfirmed disk value while keeping
/// unrelated edits from other open copies intact. Uncertain geometry is reconciled only when
/// `loaded` still has a geometry that `base` or an uncertain write could have left.
pub fn merge_edits_with_uncertain(
    base: &Options,
    uncertain: &[Options],
    loaded: &Options,
    edited: &Options,
) -> Options {
    let mut merged = loaded.clone();
    macro_rules! merge_field {
        ($($path:ident).+) => {
            if edited.$($path).+ != base.$($path).+
                || uncertain
                    .iter()
                    .any(|pending| pending.$($path).+ != base.$($path).+)
            {
                merged.$($path).+ = edited.$($path).+;
            }
        };
    }
    merge_field!(preserve_original_quality);
    merge_field!(layout_mode);
    merge_field!(output_mode);
    merge_field!(binarization);
    merge_field!(normalize_illumination);
    merge_field!(thickness);
    merge_field!(crop);
    merge_field!(match_page_size);
    merge_field!(page_alignment);
    merge_field!(margins_mm.left_mm);
    merge_field!(margins_mm.top_mm);
    merge_field!(margins_mm.right_mm);
    merge_field!(margins_mm.bottom_mm);
    merge_field!(despeckle_level);
    merge_field!(auto_dewarp);
    merge_field!(auto_dewarp_depth);
    merge_field!(reading_order);
    merge_field!(skip_blank_pages);
    let default_uncertain: Vec<PageOverride> = uncertain
        .iter()
        .map(|pending| pending.page_override_defaults.clone())
        .collect();
    merged.page_override_defaults = merge_page_override_with_uncertain(
        &base.page_override_defaults,
        &default_uncertain,
        &loaded.page_override_defaults,
        &edited.page_override_defaults,
    );
    // A page that only `loaded` has choices for does not follow the defaults that every page gets.
    let pages: BTreeSet<u32> = [base, loaded, edited]
        .into_iter()
        .chain(uncertain)
        .flat_map(|options| options.page_overrides.keys().copied())
        .collect();
    for page in pages {
        let page_uncertain: Vec<PageOverride> =
            uncertain.iter().map(|pending| pending.page(page)).collect();
        let target = merge_page_override_with_uncertain(
            &base.page(page),
            &page_uncertain,
            &loaded.page(page),
            &edited.page(page),
        );
        merged.set_page(page, target);
    }
    merged
}

pub(super) fn merge_page_override(
    base: &PageOverride,
    loaded: &PageOverride,
    edited: &PageOverride,
) -> PageOverride {
    merge_page_override_with_uncertain(base, &[], loaded, edited)
}

fn merge_page_override_with_uncertain(
    base: &PageOverride,
    uncertain: &[PageOverride],
    loaded: &PageOverride,
    edited: &PageOverride,
) -> PageOverride {
    let mut target = loaded.clone();
    // Reconcile uncertain geometry only when what is on disk could have come from our base or an
    // uncertain write; any other stored geometry belongs to another copy and stays intact.
    let uncertain_geometry = !uncertain.is_empty()
        && (loaded.same_geometry(base)
            || uncertain
                .iter()
                .any(|pending| loaded.same_geometry(pending)));
    let geometry_changed = !edited.same_geometry(base);
    let reconcile_geometry =
        uncertain_geometry && uncertain.iter().any(|pending| !pending.same_geometry(base));
    if geometry_changed || reconcile_geometry {
        if edited.rotation_degrees != target.rotation_degrees {
            // Coordinates fit only the turn they were made at.
            target.rotation_degrees = edited.rotation_degrees;
            target.manual_split = edited.manual_split;
            target.manual_skew_degrees = edited.manual_skew_degrees;
            target.manual_content_boxes = edited.manual_content_boxes.clone();
            target.manual_zones = edited.manual_zones.clone();
        }
        if edited.manual_split != base.manual_split
            || (uncertain_geometry
                && uncertain
                    .iter()
                    .any(|pending| pending.manual_split != base.manual_split))
        {
            target.manual_split = edited.manual_split;
        }
        if edited.manual_skew_degrees != base.manual_skew_degrees
            || (uncertain_geometry
                && uncertain
                    .iter()
                    .any(|pending| pending.manual_skew_degrees != base.manual_skew_degrees))
        {
            target.manual_skew_degrees = edited.manual_skew_degrees;
        }
        if edited.manual_zones != base.manual_zones
            || (uncertain_geometry
                && uncertain
                    .iter()
                    .any(|pending| pending.manual_zones != base.manual_zones))
        {
            target.manual_zones = edited.manual_zones.clone();
        }
    }
    if edited.layout_override != base.layout_override
        || uncertain
            .iter()
            .any(|pending| pending.layout_override != base.layout_override)
    {
        target.layout_override = edited.layout_override;
    }
    if edited.excluded != base.excluded
        || uncertain
            .iter()
            .any(|pending| pending.excluded != base.excluded)
    {
        target.excluded = edited.excluded;
    }
    if edited.output_mode_override != base.output_mode_override
        || uncertain
            .iter()
            .any(|pending| pending.output_mode_override != base.output_mode_override)
    {
        target.output_mode_override = edited.output_mode_override;
    }
    for half in Half::ALL {
        let rect = edited.manual_content_boxes.get(half);
        if rect != base.manual_content_boxes.get(half)
            || (uncertain_geometry
                && uncertain.iter().any(|pending| {
                    pending.manual_content_boxes.get(half) != base.manual_content_boxes.get(half)
                }))
        {
            target.manual_content_boxes.set(half, rect.copied());
        }
        let alignment = edited.placement_overrides.get(half);
        if alignment != base.placement_overrides.get(half)
            || uncertain.iter().any(|pending| {
                pending.placement_overrides.get(half) != base.placement_overrides.get(half)
            })
        {
            target.placement_overrides.set(half, alignment.copied());
        }
    }
    if edited.margins_mm != base.margins_mm
        || uncertain
            .iter()
            .any(|pending| pending.margins_mm != base.margins_mm)
    {
        target.margins_mm = edited.margins_mm;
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

fn within(value: f64, low: f64, high: f64) -> bool {
    (low..=high).contains(&value)
}

/// Puts what rounding left just off the page on its edge.
fn clip(value: &mut f64) {
    if within(*value, -BOUNDS_EPSILON, 1.0 + BOUNDS_EPSILON) {
        *value = value.clamp(0.0, 1.0);
    }
}

fn rect_is_valid(rect: &Rect) -> bool {
    within(rect.x_normalized, 0.0, 1.0)
        && within(rect.y_normalized, 0.0, 1.0)
        && rect.width_normalized > 0.0
        && rect.height_normalized > 0.0
        && rect.x_normalized + rect.width_normalized <= 1.0 + BOUNDS_EPSILON
        && rect.y_normalized + rect.height_normalized <= 1.0 + BOUNDS_EPSILON
}

fn zone_is_valid(zone: &ZonePolygon) -> bool {
    (3..=ZONE_MAX_POINTS).contains(&zone.points.len())
        && zone
            .points
            .iter()
            .all(|p| within(p.x_normalized, 0.0, 1.0) && within(p.y_normalized, 0.0, 1.0))
}

/// One stored page's choices, or `None` when the engine would refuse them.
fn stored_page(value: &Value) -> Option<PageOverride> {
    let mut page: PageOverride = serde_json::from_value(value.clone()).ok()?;
    for half in Half::ALL {
        if let Some(mut rect) = page.manual_content_boxes.get(half).copied() {
            clip(&mut rect.x_normalized);
            clip(&mut rect.y_normalized);
            clip(&mut rect.width_normalized);
            clip(&mut rect.height_normalized);
            page.manual_content_boxes.set(half, Some(rect));
        }
    }
    let zones = &mut page.manual_zones;
    let pictures = zones.picture.iter_mut().map(|zone| &mut zone.polygon);
    for point in pictures
        .chain(&mut zones.fill)
        .flat_map(|zone| &mut zone.points)
    {
        clip(&mut point.x_normalized);
        clip(&mut point.y_normalized);
    }
    page_is_valid(&page).then_some(page)
}

fn page_is_valid(page: &PageOverride) -> bool {
    let turn = page.rotation_degrees;
    let zones: Vec<&ZonePolygon> = page
        .manual_zones
        .picture
        .iter()
        .map(|zone| &zone.polygon)
        .chain(&page.manual_zones.fill)
        .collect();
    matches!(turn, 0 | 90 | 180 | 270)
        && page.manual_split.is_none_or(|split| {
            split.rotation_degrees == turn
                && within(split.x_normalized, MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX)
        })
        && page
            .manual_skew_degrees
            .is_none_or(|skew| within(skew, MANUAL_SKEW_MIN_DEGREES, MANUAL_SKEW_MAX_DEGREES))
        && Half::ALL
            .into_iter()
            .filter_map(|half| page.manual_content_boxes.get(half))
            .all(|rect| rect.rotation_degrees == turn && rect_is_valid(rect))
        && zones.len() <= PAGE_MAX_ZONES
        && zones
            .iter()
            .all(|zone| zone.rotation_degrees == turn && zone_is_valid(zone))
        && page
            .margins_mm
            .is_none_or(|margins| margins == margins.clamped())
}

/// Whether no page has more zones, or a zone more points, than the engine and a later read accept.
pub fn zones_within_limits(options: &Options) -> bool {
    options
        .page_overrides
        .values()
        .chain([&options.page_override_defaults])
        .map(|page| &page.manual_zones)
        .all(|zones| {
            zones.picture.len() + zones.fill.len() <= PAGE_MAX_ZONES
                && zones
                    .picture
                    .iter()
                    .map(|zone| &zone.polygon)
                    .chain(&zones.fill)
                    .all(|zone| zone.points.len() <= ZONE_MAX_POINTS)
        })
}

/// Which file choices were made for: the one that was opened, or that a Save wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct FileId {
    pub revision: String,
    /// The file's `witness::approval`, which also tells a change that put size and time back, or the
    /// witness of the publication that wrote it. A document knows it once it has the grant it was
    /// opened with. Without it no file is the one that was opened.
    pub version: Option<String>,
}

impl FileId {
    pub fn of(path: &Path) -> Option<Self> {
        Some(Self {
            revision: crate::engine::file_revision(path).ok()?,
            version: witness::approval(path).ok()?,
        })
    }
}

/// Why choices are not stored for the next open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotStored {
    /// The file is no longer the one the choices were made for.
    FileChanged,
    TooManyPages,
    Failed,
}

impl NotStored {
    pub fn detail_key(self) -> &'static str {
        match self {
            Self::FileChanged => "scanCleanup.choicesNotStored.fileChanged",
            Self::TooManyPages => "scanCleanup.choicesNotStored.tooManyPages",
            Self::Failed => "scanCleanup.choicesNotStored.failed",
        }
    }
}

/// One document's own choices to write.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct DocumentWrite {
    pub path: PathBuf,
    pub file: FileId,
    /// The file's SHA-256, when it is known already.
    pub sha256: Option<String>,
    /// What was read of the file as it opened.
    pub content: Option<OpenedContent>,
    /// The choices, by the pages of the file.
    pub options: Options,
    /// The choices as they were last read or written: only what changed since is written, because
    /// another copy of the same bytes shares the entry. `None` replaces the entry.
    pub base: Option<Options>,
}

/// The file at `path` and its SHA-256, or `None` when it no longer has the content that was opened, or
/// published, as `file`. `known` is that content's hash, `opened` what was read of it. It answers at once
/// for an untouched file. One that something changed is judged by its content, where that is known: macOS
/// writes the date of the last use just after it handed the file to the app, and a sync program can touch a
/// file or put the same bytes in its place. A published file is never taken for untouched, because its
/// witness cannot tell. Where the system does not tell the last change, the content decides too, and before
/// it is known the file is accepted. Can read the whole file twice: call it on a worker.
pub fn hash_unchanged(
    path: &Path,
    file: &FileId,
    known: Option<&String>,
    opened: Option<&OpenedContent>,
) -> Option<(FileId, String)> {
    // A document that never learned what it opened trusts no file.
    file.version.as_ref()?;
    let now = FileId::of(path)?;
    // The size leads the revision. Another size is another content.
    let size = |id: &FileId| id.revision.split('-').next().map(str::to_owned);
    if size(&now) != size(file) {
        return None;
    }
    let same_version = now == *file;
    let is_proven = same_version
        && now
            .version
            .as_deref()
            .is_some_and(|version| witness::proves_unchanged(version, version));
    if let Some(known) = known.filter(|_| is_proven) {
        return Some((now, known.clone()));
    }
    if !same_version && known.is_none() {
        // The metadata fact leads each kind of version.
        let fact = |id: &FileId| Some(id.version.as_deref()?.split(' ').next()?.to_owned());
        let holds = match opened? {
            OpenedContent::Whole(content) => {
                let length = std::fs::metadata(path).ok()?.len();
                witness::content_of_path(path, length).ok()? == *content
            }
            // A sample does not see every change, so nothing but the time of the last change may differ.
            OpenedContent::Sample(sample) => {
                fact(&now) == fact(file) && pilot_edit::sample(path).ok()? == *sample
            }
        };
        if !holds {
            return None;
        }
    }
    let sha256 = crate::preview_cache::hash_file(path).ok()?;
    // The file must be the same one after the reads as before them.
    let is_opened = FileId::of(path)? == now && known.is_none_or(|known| *known == sha256);
    is_opened.then_some((now, sha256))
}

/// Whether two sets of choices differ in what belongs to one document.
pub fn document_choices_differ(a: &Options, b: &Options) -> bool {
    a.page_overrides != b.page_overrides
        || a.page_override_defaults != b.page_override_defaults
        || a.margins_mm != b.margins_mm
        || a.layout_mode != b.layout_mode
        || a.output_mode != b.output_mode
}

// A detection alone must never count as an edit or displace a reader's choices.
fn detection_only(entry: &Value) -> bool {
    entry.get(DETECTION).is_some()
        && entry.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|key| key == DETECTION || key == "lastUsedAtMs")
        })
}

fn parse_page_key(key: &str) -> Option<u32> {
    let page: u32 = key.parse().ok().filter(|page| *page > 0)?;
    (page.to_string() == key).then_some(page)
}

fn raw_page_is_readable(raw: &RawValue) -> bool {
    serde_json::from_str::<Value>(raw.get())
        .ok()
        .and_then(|value| stored_page(&value))
        .is_some()
}

fn valid_last_used(raw: &RawValue) -> Option<f64> {
    serde_json::from_str::<Value>(raw.get())
        .ok()?
        .as_f64()
        .filter(|used| used.is_finite() && *used >= 0.0)
}

/// What parts of one document's stored cleanup choices could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnreadableChoices {
    /// Positive 1-based page numbers whose stored overrides could not be read.
    pub pages: BTreeSet<u32>,
    /// Whether something else in the document's entry could not be read (the whole entry,
    /// `pageOverrideDefaults`, or a non-page key inside `overrides`).
    pub other: bool,
}

impl UnreadableChoices {
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty() && !self.other
    }

    pub fn merge(&mut self, other: Self) {
        self.pages.extend(other.pages);
        self.other |= other.other;
    }
}

/// The readable choices of one document entry together with any unreadable parts kept aside.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocumentChoices {
    pub options: Option<Options>,
    pub unreadable: UnreadableChoices,
}

impl DocumentChoices {
    /// True when the document's entry could not be read as a whole, so rewriting it would
    /// destroy unreadable data.
    pub fn is_whole_unreadable(&self) -> bool {
        self.options.is_none() && !self.unreadable.is_empty()
    }
}

/// One candidate source entry for moving raw unreadable choices across a Save.
#[derive(Clone, Debug)]
pub struct CarryUnreadableSource {
    pub sha256: String,
    pub changes: Vec<(PageMap, super::review::Carried)>,
    /// Exact raw JSON of the source entry observed when this transfer was prepared.
    /// The source entry is removed only if its locked raw JSON still matches this value.
    pub expected_raw: Option<String>,
    /// Last readable choices known for this source when Scan Cleanup was already loaded,
    /// used to merge newer readable choices written by another copy on the shared hash.
    pub source_base: Option<Options>,
}

/// Candidate source document entries (ordered newest-first) from which a write for a saved PDF
/// should move any raw unreadable choices, mapping page numbers through the Save's page changes
/// under the `WRITE` lock and removing the superseded source entry only if it is unchanged and
/// every raw value of it is accounted for at the destination.
#[derive(Clone, Debug)]
pub struct CarryUnreadableFrom {
    pub sources: Vec<CarryUnreadableSource>,
}

/// Raw unreadable parts extracted from a source document entry, already mapped to a destination
/// file's pages so they can be stored verbatim without losing their JSON bytes.
#[derive(Debug, Default)]
struct CarriedUnreadable {
    overrides: Unknown,
    page_override_defaults: Option<Box<RawValue>>,
    unmapped: Vec<Box<RawValue>>,
}

impl CarriedUnreadable {
    fn is_empty(&self) -> bool {
        self.overrides.is_empty()
            && self.page_override_defaults.is_none()
            && self.unmapped.is_empty()
    }
}

fn raw_unmapped_page(page: u32, raw_page: &RawValue) -> Option<Box<RawValue>> {
    RawValue::from_string(format!(
        "{{\"page\":{page},\"override\":{}}}",
        raw_page.get()
    ))
    .ok()
}

fn raw_unmapped_override_key(key: &str, raw_page: &RawValue) -> Option<Box<RawValue>> {
    let encoded_key = serde_json::to_string(key).ok()?;
    RawValue::from_string(format!(
        "{{\"key\":{encoded_key},\"override\":{}}}",
        raw_page.get()
    ))
    .ok()
}

fn raw_unmapped_entry(raw_entry: &RawValue) -> Option<Box<RawValue>> {
    RawValue::from_string(format!("{{\"entry\":{}}}", raw_entry.get())).ok()
}

fn raw_unmapped_field(name: &str, raw: &RawValue) -> Option<Box<RawValue>> {
    RawValue::from_string(format!("{{\"{name}\":{}}}", raw.get())).ok()
}

fn push_unique_raw(list: &mut Vec<Box<RawValue>>, item: Box<RawValue>) {
    if !list.iter().any(|existing| existing.get() == item.get()) {
        list.push(item);
    }
}

/// Reads one parsed `documentOverrides` entry, returning readable choices alongside any unreadable
/// page keys or entry fields. Shared by `Saved::document_read` and eviction safety checks.
fn read_document_entry(entry: &Value, preferences: &Options) -> DocumentChoices {
    if detection_only(entry) {
        return DocumentChoices::default();
    }
    let whole_unreadable = || DocumentChoices {
        options: None,
        unreadable: UnreadableChoices {
            pages: BTreeSet::new(),
            other: true,
        },
    };
    if !entry.is_object()
        || entry["lastUsedAtMs"]
            .as_f64()
            .is_none_or(|used| !used.is_finite() || used < 0.0)
    {
        return whole_unreadable();
    }
    let pages = match entry.get("overrides") {
        None => None,
        Some(pages) => {
            let Some(pages) = pages.as_object() else {
                return whole_unreadable();
            };
            if pages.len() > DOCUMENT_MAX_PAGES {
                return whole_unreadable();
            }
            Some(pages)
        }
    };
    let mut options = preferences.clone();
    let mut unreadable = UnreadableChoices::default();
    if entry["marginsMm"].is_object() {
        options.margins_mm = margins(&entry["marginsMm"], Margins::default());
    }
    options.layout_mode = choice(&entry["layoutMode"], LayoutMode::Auto);
    options.output_mode = match choice(&entry["outputMode"], OutputMode::Auto) {
        // The old app opens a stored `mixed` as Auto.
        OutputMode::Mixed => OutputMode::Auto,
        mode => mode,
    };
    if let Some(defaults) = entry.get("pageOverrideDefaults") {
        if let Some(mut defaults) = stored_page(defaults) {
            if defaults.margins_mm == Some(options.margins_mm) {
                defaults.margins_mm = None;
            }
            options.page_override_defaults = defaults;
        } else {
            unreadable.other = true;
        }
    }
    if let Some(pages) = pages {
        for (key, value) in pages {
            match parse_page_key(key) {
                Some(page) => match stored_page(value) {
                    Some(choice) => options.set_page(page, choice),
                    None => {
                        unreadable.pages.insert(page);
                    }
                },
                None => {
                    unreadable.other = true;
                }
            }
        }
    }
    if let Some(carried) = entry.get(UNREADABLE_OVERRIDES)
        && carried.as_array().is_none_or(|items| !items.is_empty())
    {
        unreadable.other = true;
    }
    DocumentChoices {
        options: Some(options),
        unreadable,
    }
}

/// Returns `(is_user_choice, last_used_at_ms)` when `raw` can safely be evicted to make room for a
/// newer document. Entries that cannot be read, or that hold any unreadable page override,
/// `pageOverrideDefaults`, non-page key, or `unreadableOverrides`, are never evicted.
fn evictable_entry(raw: &RawValue) -> Option<(bool, f64)> {
    let entry: Value = serde_json::from_str(raw.get()).ok()?;
    let used = entry["lastUsedAtMs"]
        .as_f64()
        .filter(|used| used.is_finite() && *used >= 0.0)?;
    if detection_only(&entry) {
        return Some((false, used));
    }
    if !read_document_entry(&entry, &Options::default())
        .unreadable
        .is_empty()
    {
        return None;
    }
    Some((true, used))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordResult {
    Stored,
    TooManyPages,
    Unreadable,
    NoRoom,
    /// Destination could not account for every raw value carried from a superseded source
    /// (for example because the destination already holds a malformed `unreadableOverrides`).
    CarryIncomplete,
}

fn last_used(entry: &RawValue) -> Option<f64> {
    serde_json::from_str::<Value>(entry.get()).ok()?["lastUsedAtMs"].as_f64()
}

impl Saved {
    /// Extracts raw unreadable parts from `source_sha256` and maps unreadable page overrides
    /// through `changes` (including returning pages restored by Undo). Pages that cannot be mapped
    /// (deleted by the Save) are kept under their old page number in `unmapped`.
    fn extract_carried_unreadable(
        &self,
        source_sha256: &str,
        changes: &[(PageMap, super::review::Carried)],
    ) -> CarriedUnreadable {
        let mut carried = CarriedUnreadable::default();
        let Some(block) = self.other_blocks.get(DOCUMENTS) else {
            return carried;
        };
        let Ok(entries) = serde_json::from_str::<Unknown>(block.get()) else {
            return carried;
        };
        let Some((_, raw)) = entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(source_sha256))
        else {
            return carried;
        };
        if let Ok(value) = serde_json::from_str::<Value>(raw.get())
            && detection_only(&value)
        {
            return carried;
        }
        let Ok(existing) = serde_json::from_str::<Unknown>(raw.get()) else {
            if let Some(item) = raw_unmapped_entry(raw) {
                carried.unmapped.push(item);
            }
            return carried;
        };
        let whole_unreadable = !existing
            .get("lastUsedAtMs")
            .is_some_and(|v| valid_last_used(v).is_some())
            || existing.get("overrides").is_some_and(|raw_overrides| {
                !serde_json::from_str::<Unknown>(raw_overrides.get())
                    .is_ok_and(|parsed| parsed.len() <= DOCUMENT_MAX_PAGES)
            });
        if whole_unreadable {
            if let Some(item) = raw_unmapped_entry(raw) {
                carried.unmapped.push(item);
            }
            return carried;
        }
        if let Some(raw_defaults) = existing.get("pageOverrideDefaults")
            && !raw_page_is_readable(raw_defaults)
        {
            carried.page_override_defaults = Some(raw_defaults.clone());
        }
        if let Some(raw_overrides) = existing.get("overrides")
            && let Ok(existing_overrides) = serde_json::from_str::<Unknown>(raw_overrides.get())
        {
            for (key, raw_page) in existing_overrides {
                match parse_page_key(&key) {
                    Some(old_page) => {
                        if !raw_page_is_readable(&raw_page) {
                            match super::review::map_page(
                                old_page,
                                changes.iter().map(|(map, carried)| (map, carried)),
                            ) {
                                Some(new_page) => {
                                    carried.overrides.insert(new_page.to_string(), raw_page);
                                }
                                None => {
                                    if let Some(item) = raw_unmapped_page(old_page, &raw_page) {
                                        push_unique_raw(&mut carried.unmapped, item);
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        carried.overrides.insert(key, raw_page);
                    }
                }
            }
        }
        if let Some(raw_list) = existing.get(UNREADABLE_OVERRIDES) {
            match serde_json::from_str::<Vec<Box<RawValue>>>(raw_list.get()) {
                Ok(items) => {
                    for item in items {
                        push_unique_raw(&mut carried.unmapped, item);
                    }
                }
                Err(_) => {
                    if let Some(item) = raw_unmapped_field(UNREADABLE_OVERRIDES, raw_list) {
                        push_unique_raw(&mut carried.unmapped, item);
                    }
                }
            }
        }
        carried
    }

    /// Updates the entry of the document with this SHA-256, keeping any unreadable page override,
    /// `pageOverrideDefaults`, or `unreadableOverrides` untouched unless a new valid choice
    /// replaces that page (or defaults). When moving carried unreadable parts from a superseded
    /// hash, `supersede_sha256` is removed in the same atomic write before checking capacity. A
    /// whole-unreadable entry is refused rather than overwritten. Beyond 50 the oldest fully
    /// readable entry makes room; an entry that cannot be read or contains unreadable parts is
    /// never removed.
    fn record_document(
        &mut self,
        sha256: &str,
        options: &Options,
        carried: Option<&CarriedUnreadable>,
        supersede_sha256: Option<&str>,
        now_ms: f64,
    ) -> RecordResult {
        if options.page_overrides.len() > DOCUMENT_MAX_PAGES {
            return RecordResult::TooManyPages;
        }
        let pages: BTreeMap<&u32, &PageOverride> = options
            .page_overrides
            .iter()
            .filter(|(_, page)| page_is_valid(page))
            .collect();
        let defaults = &options.page_override_defaults;
        let mut entries: Unknown = match self.other_blocks.get(DOCUMENTS) {
            None => Unknown::new(),
            Some(block) => match serde_json::from_str(block.get()) {
                Ok(entries) => entries,
                Err(_) => return RecordResult::Unreadable,
            },
        };
        let mut entry: Unknown = match entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(sha256))
        {
            None => Unknown::new(),
            Some((_, raw)) => {
                let Ok(existing) = serde_json::from_str::<Unknown>(raw.get()) else {
                    return RecordResult::Unreadable;
                };
                let is_detection_only = existing.contains_key(DETECTION)
                    && existing
                        .keys()
                        .all(|key| key == DETECTION || key == "lastUsedAtMs");
                if !is_detection_only {
                    if !existing
                        .get("lastUsedAtMs")
                        .is_some_and(|raw| valid_last_used(raw).is_some())
                    {
                        return RecordResult::Unreadable;
                    }
                    if let Some(raw_overrides) = existing.get("overrides") {
                        let Ok(parsed) = serde_json::from_str::<Unknown>(raw_overrides.get())
                        else {
                            return RecordResult::Unreadable;
                        };
                        if parsed.len() > DOCUMENT_MAX_PAGES {
                            return RecordResult::Unreadable;
                        }
                    }
                }
                existing
            }
        };
        let mut own = false;
        let mut all_carried_accounted_for = true;
        let mut extra_unmapped: Vec<Box<RawValue>> = Vec::new();
        let mut next_overrides = Unknown::new();
        if let Some(raw_overrides) = entry.get("overrides")
            && let Ok(existing_overrides) = serde_json::from_str::<Unknown>(raw_overrides.get())
        {
            for (key, raw_page) in existing_overrides {
                match parse_page_key(&key) {
                    Some(page) => {
                        if !raw_page_is_readable(&raw_page) && !pages.contains_key(&page) {
                            next_overrides.insert(key, raw_page);
                        }
                    }
                    None => {
                        next_overrides.insert(key, raw_page);
                    }
                }
            }
        }
        if let Some(carried) = carried {
            for (key, raw_page) in &carried.overrides {
                match parse_page_key(key) {
                    Some(page) => {
                        if pages.contains_key(&page) {
                            continue;
                        }
                        if let Some(existing_raw) = next_overrides.get(key) {
                            if existing_raw.get() != raw_page.get() {
                                match raw_unmapped_page(page, raw_page) {
                                    Some(item) => push_unique_raw(&mut extra_unmapped, item),
                                    None => all_carried_accounted_for = false,
                                }
                            }
                        } else {
                            next_overrides.insert(key.clone(), raw_page.clone());
                        }
                    }
                    None => {
                        if let Some(existing_raw) = next_overrides.get(key) {
                            if existing_raw.get() != raw_page.get() {
                                match raw_unmapped_override_key(key, raw_page) {
                                    Some(item) => push_unique_raw(&mut extra_unmapped, item),
                                    None => all_carried_accounted_for = false,
                                }
                            }
                        } else {
                            next_overrides.insert(key.clone(), raw_page.clone());
                        }
                    }
                }
            }
        }
        for (&page, page_override) in &pages {
            let Ok(raw) = serde_json::value::to_raw_value(page_override) else {
                return RecordResult::NoRoom;
            };
            next_overrides.insert(page.to_string(), raw);
        }
        if next_overrides.len() > DOCUMENT_MAX_PAGES {
            return RecordResult::TooManyPages;
        }
        if !next_overrides.is_empty() {
            let Ok(raw) = serde_json::value::to_raw_value(&next_overrides) else {
                return RecordResult::NoRoom;
            };
            own = true;
            entry.insert("overrides".into(), raw);
        } else {
            entry.remove("overrides");
        }
        if !defaults.is_default() && page_is_valid(defaults) {
            let Ok(raw) = serde_json::value::to_raw_value(defaults) else {
                return RecordResult::NoRoom;
            };
            own = true;
            entry.insert("pageOverrideDefaults".into(), raw);
        } else if let Some(existing_defaults) = entry
            .get("pageOverrideDefaults")
            .filter(|raw| !raw_page_is_readable(raw))
        {
            own = true;
            if let Some(raw_defaults) =
                carried.and_then(|carried| carried.page_override_defaults.as_ref())
                && existing_defaults.get() != raw_defaults.get()
            {
                match raw_unmapped_field("pageOverrideDefaults", raw_defaults) {
                    Some(item) => push_unique_raw(&mut extra_unmapped, item),
                    None => all_carried_accounted_for = false,
                }
            }
        } else if let Some(raw_defaults) =
            carried.and_then(|carried| carried.page_override_defaults.as_ref())
        {
            own = true;
            entry.insert("pageOverrideDefaults".into(), raw_defaults.clone());
        } else {
            entry.remove("pageOverrideDefaults");
        }
        let carried_unmapped = carried.map(|carried| carried.unmapped.as_slice());
        let has_new_unmapped =
            !extra_unmapped.is_empty() || carried_unmapped.is_some_and(|items| !items.is_empty());
        match entry.get(UNREADABLE_OVERRIDES) {
            Some(existing_raw) => {
                match serde_json::from_str::<Vec<Box<RawValue>>>(existing_raw.get()) {
                    Ok(mut items) => {
                        if let Some(carried_items) = carried_unmapped {
                            for item in carried_items {
                                push_unique_raw(&mut items, item.clone());
                            }
                        }
                        for item in extra_unmapped {
                            push_unique_raw(&mut items, item);
                        }
                        if !items.is_empty() {
                            let Ok(raw) = serde_json::value::to_raw_value(&items) else {
                                return RecordResult::NoRoom;
                            };
                            own = true;
                            entry.insert(UNREADABLE_OVERRIDES.into(), raw);
                        } else {
                            entry.remove(UNREADABLE_OVERRIDES);
                        }
                    }
                    Err(_) => {
                        // Preserve an unreadable `unreadableOverrides` field untouched; if the
                        // move needed to store unmapped source values here, abort the move so
                        // the source stays intact instead of dropping them.
                        if has_new_unmapped {
                            all_carried_accounted_for = false;
                        }
                        own = true;
                    }
                }
            }
            None if has_new_unmapped => {
                let mut items: Vec<Box<RawValue>> = Vec::new();
                if let Some(carried_items) = carried_unmapped {
                    for item in carried_items {
                        push_unique_raw(&mut items, item.clone());
                    }
                }
                for item in extra_unmapped {
                    push_unique_raw(&mut items, item);
                }
                if !items.is_empty() {
                    let Ok(raw) = serde_json::value::to_raw_value(&items) else {
                        return RecordResult::NoRoom;
                    };
                    own = true;
                    entry.insert(UNREADABLE_OVERRIDES.into(), raw);
                }
            }
            None => {}
        }
        if carried.is_some() && !all_carried_accounted_for {
            return RecordResult::CarryIncomplete;
        }
        for (key, value) in [
            (
                "marginsMm",
                (options.margins_mm != self.preferences.margins_mm)
                    .then(|| serde_json::value::to_raw_value(&options.margins_mm).ok())
                    .flatten(),
            ),
            (
                "layoutMode",
                (options.layout_mode != LayoutMode::Auto)
                    .then(|| serde_json::value::to_raw_value(&options.layout_mode).ok())
                    .flatten(),
            ),
            (
                "outputMode",
                (options.output_mode != OutputMode::Auto)
                    .then(|| serde_json::value::to_raw_value(&options.output_mode).ok())
                    .flatten(),
            ),
        ] {
            match value {
                Some(value) => {
                    own = true;
                    entry.insert(key.into(), value);
                }
                None => {
                    entry.remove(key);
                }
            }
        }
        entries.retain(|key, _| !key.eq_ignore_ascii_case(sha256));
        if own {
            if let Some(superseded) = supersede_sha256 {
                entries.retain(|key, _| !key.eq_ignore_ascii_case(superseded));
            }
            // Later than every other entry even if the clock went back, so the times keep the order.
            let used = entries
                .values()
                .filter_map(|entry| last_used(entry))
                .fold(now_ms, |used, other| used.max(other + 1.0));
            let Ok(used) = serde_json::value::to_raw_value(&used) else {
                return RecordResult::NoRoom;
            };
            entry.insert("lastUsedAtMs".into(), used);
            let Ok(entry) = serde_json::value::to_raw_value(&entry) else {
                return RecordResult::NoRoom;
            };
            while entries.len() >= MAX_DOCUMENTS {
                let oldest = entries
                    .iter()
                    .filter_map(|(key, raw)| {
                        let (is_user_choice, used) = evictable_entry(raw)?;
                        Some((key.clone(), is_user_choice, used))
                    })
                    .min_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)));
                let Some((oldest, _, _)) = oldest else {
                    return RecordResult::NoRoom;
                };
                entries.remove(&oldest);
            }
            entries.insert(sha256.to_ascii_lowercase(), entry);
        }
        let Ok(block) = serde_json::value::to_raw_value(&entries) else {
            return RecordResult::NoRoom;
        };
        self.other_blocks.insert(DOCUMENTS.into(), block);
        RecordResult::Stored
    }

    /// The old app's entry for the document with this SHA-256.
    fn document_entry(&self, sha256: &str) -> Option<Value> {
        let entries: Unknown =
            serde_json::from_str(self.other_blocks.get(DOCUMENTS)?.get()).ok()?;
        let (_, entry) = entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(sha256))?;
        serde_json::from_str(entry.get()).ok()
    }

    /// Exact raw JSON of the document entry for `sha256`, if present.
    pub fn raw_document_entry(&self, sha256: &str) -> Option<String> {
        let entries: Unknown =
            serde_json::from_str(self.other_blocks.get(DOCUMENTS)?.get()).ok()?;
        entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(sha256))
            .map(|(_, raw)| raw.get().to_owned())
    }

    /// Whether the old app left choices for any document, so that hashing one can find something.
    pub fn has_documents(&self) -> bool {
        self.other_blocks
            .get(DOCUMENTS)
            .and_then(|block| serde_json::from_str::<Unknown>(block.get()).ok())
            .is_some_and(|entries| !entries.is_empty())
    }

    /// The preferences with the readable choices saved for the document with this SHA-256, plus
    /// any unreadable page overrides or entry fields kept aside instead of hiding good pages.
    pub fn document_read(&self, sha256: &str) -> DocumentChoices {
        let Some(entry) = self.document_entry(sha256) else {
            return DocumentChoices::default();
        };
        read_document_entry(&entry, &self.preferences)
    }

    /// The readable choices saved for the document with this SHA-256, if any.
    #[cfg(test)]
    pub fn document_options(&self, sha256: &str) -> Option<Options> {
        self.document_read(sha256).options
    }

    /// Records `options`' document-wide preferences for every document. Per-document choices
    /// (page overrides, layout mode, output mode, margins) go to `record_document`.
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

fn save_checked(profile: &Path, saved: &Saved) -> Result<(), fsio::AtomicWriteError> {
    let mut saved = saved.clone();
    let documents = saved.other_blocks.get(DOCUMENTS);
    if !documents.is_some_and(|block| block.get().starts_with('{')) {
        let empty = RawValue::from_string("{}".to_owned())
            .map_err(|error| fsio::AtomicWriteError::BeforeReplace(error.into()))?;
        saved.other_blocks.insert(DOCUMENTS.to_owned(), empty);
    }
    let mut bytes = serde_json::to_vec_pretty(&saved.file())
        .map_err(|error| fsio::AtomicWriteError::BeforeReplace(error.into()))?;
    bytes.push(b'\n');
    fsio::write_atomic_checked(&path(profile), &bytes)
}

/// Writes the file in one replacement.
pub fn save(profile: &Path, saved: &Saved) -> std::io::Result<()> {
    save_checked(profile, saved).map_err(fsio::AtomicWriteError::into_io)
}

/// Reads, records and writes `options`' general preferences in one step.
#[cfg(test)]
pub fn update(profile: &Path, options: &Options, now_ms: f64) -> std::io::Result<()> {
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = load_locked(profile, now_ms)?;
    saved.record(options);
    save(profile, &saved)
}

/// One write at a time.
static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Read cache data without ever quarantining or replacing damaged user settings.
fn for_detection(profile: &Path) -> Option<Saved> {
    let file = path(profile);
    match crate::store::replace::read_recovered(&file, || std::fs::read(&file)).ok()? {
        Some(bytes) => decode(&bytes),
        None => Some(Saved::default()),
    }
}

pub(super) fn detection(profile: &Path, sha256: &str) -> Option<String> {
    let mut entry = for_detection(profile)?.document_entry(sha256)?;
    match entry.get_mut(DETECTION)?.take() {
        Value::String(data) => Some(data),
        _ => None,
    }
}

/// Store the analysis in the same entry that is forgotten or evicted with this file.
/// Only the last few analyses survive. Eviction leaves every user choice intact.
pub(super) fn keep_detection(profile: &Path, sha256: &str, data: String) -> Option<()> {
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = for_detection(profile)?;
    let mut entries: Unknown = match saved.other_blocks.get(DOCUMENTS) {
        None => Unknown::new(),
        Some(block) => serde_json::from_str(block.get()).ok()?,
    };
    let key = entries
        .keys()
        .find(|k| k.eq_ignore_ascii_case(sha256))
        .cloned()
        .unwrap_or_else(|| sha256.to_owned());
    let mut older = Vec::new();
    for (other, raw) in &entries {
        if *other != key && raw.get().contains(DETECTION) {
            let entry: Value = serde_json::from_str(raw.get()).ok()?;
            if entry.get(DETECTION).is_some() {
                older.push((other.clone(), entry["lastUsedAtMs"].as_f64().unwrap_or(0.0)));
            }
        }
    }
    older.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (old, _) in older.into_iter().skip(MAX_DETECTIONS - 1) {
        let mut entry: Unknown = serde_json::from_str(entries.remove(&old)?.get()).ok()?;
        entry.remove(DETECTION);
        if entry.keys().any(|key| key != "lastUsedAtMs") {
            entries.insert(old, serde_json::value::to_raw_value(&entry).ok()?);
        }
    }
    let mut entry: Unknown = match entries.remove(&key) {
        Some(raw) => serde_json::from_str(raw.get()).ok()?,
        None if entries.len() < MAX_DOCUMENTS => Unknown::new(),
        None => return None,
    };
    entry.insert(
        DETECTION.into(),
        serde_json::value::to_raw_value(&data).ok()?,
    );
    entry
        .entry("lastUsedAtMs".to_owned())
        .or_insert(serde_json::value::to_raw_value(&now_ms()).ok()?);
    entries.insert(key, serde_json::value::to_raw_value(&entry).ok()?);
    saved.other_blocks.insert(
        DOCUMENTS.into(),
        serde_json::value::to_raw_value(&entries).ok()?,
    );
    save(profile, &saved).ok()
}

/// Reads the current profile file, overlays only the changed fields in `patch`, and saves.
pub fn update_patch(profile: &Path, patch: &GeneralPatch, now_ms: f64) -> std::io::Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = load_locked(profile, now_ms)?;
    saved.apply_patch(patch);
    save(profile, &saved)
}

/// The worker reads the prior entry under the same lock as the write. A pending
/// first load needs that entry even when it finishes after the write.
#[derive(Debug, PartialEq)]
pub struct DocumentStored {
    pub file: FileId,
    pub sha256: String,
    pub previous: Option<Options>,
    /// Exact raw JSON stored for `sha256` after this write, if an entry exists.
    pub raw_entry: Option<String>,
    /// Whether the stored entry for `sha256` holds any unreadable parts.
    pub has_unreadable: bool,
}

/// Prepared choices and reconciliation inputs built under `WRITE` once the actual on-disk entry
/// for the document has been read.
pub struct PreparedDocumentWrite {
    pub options: Options,
    pub base: Option<Options>,
    pub uncertain: Vec<Options>,
    pub carry_unreadable: Option<CarryUnreadableFrom>,
}

/// Result of preparing a document write from the locked `Saved` snapshot.
pub enum PrepareDocumentWrite<T> {
    Write(Box<PreparedDocumentWrite>, T),
    Skip,
}

/// Outcome of `write_document_with`, distinguishing a failure before replacing the settings file
/// from a directory-flush failure after replacement.
pub enum DocumentWriteOutcome {
    Stored(DocumentStored),
    Skipped,
    Refused(NotStored),
    /// The settings file was replaced on disk, then its directory flush failed.
    Uncertain {
        previous: Option<Options>,
        error: std::io::Error,
    },
    Failed(std::io::Error),
}

/// Puts the changes prepared under `WRITE` on the document's stored entry and settles the caller's
/// state before releasing `WRITE`, distinguishing a failure before replacement from one after it.
#[expect(
    clippy::too_many_arguments,
    reason = "reconciled write takes the file identity, lock callbacks, and timestamp directly"
)]
pub fn write_document_with<T>(
    profile: &Path,
    path: &Path,
    file: &FileId,
    sha256: Option<&String>,
    content: Option<&OpenedContent>,
    now_ms: f64,
    prepare: impl FnOnce(&Saved, Option<&Options>) -> PrepareDocumentWrite<T>,
    settle: impl FnOnce(T, &DocumentWriteOutcome),
) -> DocumentWriteOutcome {
    // Hashing can take long. Other documents may write meanwhile.
    let found = hash_unchanged(path, file, sha256, content);
    let Some((file, sha256)) = found else {
        return DocumentWriteOutcome::Refused(NotStored::FileChanged);
    };
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut saved = match load_locked(profile, now_ms) {
        Ok(saved) => saved,
        Err(error) => return DocumentWriteOutcome::Failed(error),
    };
    let previous = saved.document_read(&sha256);
    let (prepared, context) = match prepare(&saved, previous.options.as_ref()) {
        PrepareDocumentWrite::Write(prepared, context) => (*prepared, context),
        PrepareDocumentWrite::Skip => return DocumentWriteOutcome::Skipped,
    };
    if previous.is_whole_unreadable() {
        let outcome = DocumentWriteOutcome::Refused(NotStored::Failed);
        settle(context, &outcome);
        return outcome;
    }
    let carried = prepared.carry_unreadable.as_ref().and_then(|carry| {
        carry.sources.iter().find_map(|source| {
            if source.sha256.eq_ignore_ascii_case(&sha256) {
                return None;
            }
            let carried = saved.extract_carried_unreadable(&source.sha256, &source.changes);
            if carried.is_empty() {
                return None;
            }
            let current_raw = saved.raw_document_entry(&source.sha256);
            let source_unchanged =
                source.expected_raw.is_some() && source.expected_raw == current_raw;
            Some((source.sha256.as_str(), carried, source_unchanged))
        })
    });
    let options = match (&prepared.base, &previous.options) {
        (Some(base), Some(stored)) => {
            merge_edits_with_uncertain(base, &prepared.uncertain, stored, &prepared.options)
        }
        _ => prepared.options,
    };
    let record_result = match &carried {
        Some((source_sha256, carried, true)) => {
            match saved.record_document(
                &sha256,
                &options,
                Some(carried),
                Some(*source_sha256),
                now_ms,
            ) {
                RecordResult::CarryIncomplete => {
                    // Destination cannot account for every raw value of the source: keep the
                    // source untouched and write only the destination's readable choices without
                    // creating a second copy of the source's raw values.
                    saved.record_document(&sha256, &options, None, None, now_ms)
                }
                other => other,
            }
        }
        _ => saved.record_document(&sha256, &options, None, None, now_ms),
    };
    let outcome = match record_result {
        RecordResult::Stored => match save_checked(profile, &saved) {
            Ok(()) => {
                let raw_entry = saved.raw_document_entry(&sha256);
                let has_unreadable = !saved.document_read(&sha256).unreadable.is_empty();
                DocumentWriteOutcome::Stored(DocumentStored {
                    file,
                    sha256,
                    previous: previous.options,
                    raw_entry,
                    has_unreadable,
                })
            }
            Err(fsio::AtomicWriteError::AfterReplace(error)) => DocumentWriteOutcome::Uncertain {
                previous: previous.options,
                error,
            },
            Err(fsio::AtomicWriteError::BeforeReplace(error)) => {
                DocumentWriteOutcome::Failed(error)
            }
        },
        RecordResult::TooManyPages => DocumentWriteOutcome::Refused(NotStored::TooManyPages),
        RecordResult::Unreadable | RecordResult::NoRoom | RecordResult::CarryIncomplete => {
            DocumentWriteOutcome::Refused(NotStored::Failed)
        }
    };
    settle(context, &outcome);
    outcome
}

/// Puts the changes of `document` on its stored entry and returns its file and SHA-256, or why nothing was
/// written. Hashes the file, so never on the UI thread. The caller keeps the writes of one file in
/// order.
#[cfg(test)]
pub fn write_document(
    profile: &Path,
    document: &DocumentWrite,
    now_ms: f64,
) -> std::io::Result<Result<DocumentStored, NotStored>> {
    match write_document_with(
        profile,
        &document.path,
        &document.file,
        document.sha256.as_ref(),
        document.content.as_ref(),
        now_ms,
        |_, _| {
            PrepareDocumentWrite::Write(
                Box::new(PreparedDocumentWrite {
                    options: document.options.clone(),
                    base: document.base.clone(),
                    uncertain: Vec::new(),
                    carry_unreadable: None,
                }),
                (),
            )
        },
        |(), _| {},
    ) {
        DocumentWriteOutcome::Stored(saved) => Ok(Ok(saved)),
        DocumentWriteOutcome::Skipped => unreachable!("write_document always writes"),
        DocumentWriteOutcome::Refused(reason) => Ok(Err(reason)),
        DocumentWriteOutcome::Uncertain { error, .. } | DocumentWriteOutcome::Failed(error) => {
            Err(error)
        }
    }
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
    fn general_preferences_carry_no_per_document_choices() {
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
    fn expiring_detection_never_removes_page_choices() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let mut saved = Saved::default();
        let choices = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        assert_eq!(
            saved.record_document("old", &choices, None, None, 1.0),
            RecordResult::Stored
        );
        save(profile, &saved).unwrap();
        keep_detection(profile, "old", "first".into()).unwrap();
        for name in ["one", "two", "three"] {
            keep_detection(profile, name, name.into()).unwrap();
        }
        assert!(detection(profile, "old").is_none());
        let saved = load(profile, now_ms()).unwrap();
        assert_eq!(saved.document_options("old"), Some(choices));
        assert!(saved.document_options("three").is_none());
        assert_eq!(detection(profile, "three").as_deref(), Some("three"));
    }

    #[test]
    fn a_bad_file_is_moved_aside_and_defaults_are_used() {
        let dir = scratch("corrupt");
        std::fs::write(path(&dir), b"{ not json").unwrap();
        assert_eq!(load(&dir, 7.0).unwrap().preferences, Options::default());
        assert!(!path(&dir).exists());
        assert_eq!(
            std::fs::read(dir.join(format!("{FILE_NAME}.7.corrupt"))).unwrap(),
            b"{ not json"
        );
        assert_eq!(load(&dir, 8.0).unwrap().preferences, Options::default());
        assert!(take_reset(&dir));
        assert!(!take_reset(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_move_aside_keeps_the_damaged_settings_and_refuses_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let bytes = b"{ damaged";
        std::fs::write(path(profile), bytes).unwrap();
        // A file cannot replace a directory on any platform.
        let backup = profile.join(format!("{FILE_NAME}.7.corrupt"));
        std::fs::create_dir(&backup).unwrap();
        let patch = GeneralPatch {
            thickness: Some(3),
            ..Default::default()
        };
        assert!(load(profile, 7.).is_err());
        assert!(update_patch(profile, &patch, 7.).is_err());
        assert_eq!(std::fs::read(path(profile)).unwrap(), bytes);
        assert!(!take_reset(profile));

        std::fs::remove_dir(&backup).unwrap();
        update_patch(profile, &patch, 7.).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        assert_eq!(load(profile, 8.).unwrap().preferences.thickness, 3);
        assert!(take_reset(profile));
        assert!(!take_reset(profile));
    }

    #[test]
    fn a_write_keeps_the_reset_for_the_first_panel_of_its_profile() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let other = tempfile::tempdir().unwrap();
        load(profile, 1.).unwrap();
        assert!(!take_reset(profile));
        std::fs::write(path(profile), b"{ damaged").unwrap();
        let patch = GeneralPatch {
            thickness: Some(3),
            ..Default::default()
        };
        update_patch(profile, &patch, 2.).unwrap();
        assert_eq!(load(profile, 3.).unwrap().preferences.thickness, 3);
        assert!(!take_reset(other.path()));
        assert!(take_reset(profile));
        assert!(!take_reset(profile));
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

        let merged = merge_edits(&Options::default(), &loaded, &edited);
        assert_eq!(merged.binarization, Binarization::Wolf);
        assert_eq!(merged.margins_mm, Margins::all(8.0));
        assert!(!merged.crop);
        assert!(merged.page(2).excluded);
        assert_eq!(merged.page(3).output_mode_override, Some(OutputMode::Color));
    }

    #[test]
    fn a_choice_taken_back_is_an_edit_and_the_rest_stays() {
        let mut base = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        base.edit_page(1, |page| page.excluded = true);
        base.edit_page(2, |page| page.excluded = true);
        let mut stored = base.clone();
        stored.edit_page(2, |page| page.layout_override = PageLayout::Spread);
        stored.edit_page(3, |page| page.excluded = true);
        let mut edited = base.clone();
        edited.reset_pages([1, 2]);
        edited.layout_mode = LayoutMode::Auto;

        let merged = merge_edits(&base, &stored, &edited);
        assert_eq!(merged.layout_mode, LayoutMode::Auto);
        assert!(!merged.page_overrides.contains_key(&1));
        assert!(!merged.page(2).excluded);
        assert_eq!(merged.page(2).layout_override, PageLayout::Spread);
        assert!(merged.page(3).excluded);
    }

    #[test]
    fn a_cut_never_joins_a_turn_it_was_not_made_at() {
        let mut loaded = Options::default();
        loaded.edit_page(1, |page| page.rotate_to(90));
        loaded.edit_page(2, |page| page.rotate_to(90));
        let mut edited = Options::default();
        edited.edit_page(1, |page| {
            page.manual_split = Some(Split {
                x_normalized: 0.4,
                rotation_degrees: 0,
            });
        });
        edited.edit_page(2, |page| page.excluded = true);
        let merged = merge_edits(&Options::default(), &loaded, &edited);
        assert_eq!(merged.page(1).rotation_degrees, 0);
        assert!(merged.page(1).manual_split.is_some());
        assert_eq!(merged.page(2).rotation_degrees, 90);
        for page in [1, 2] {
            let stored = json!(merged.page(page));
            assert_eq!(stored_page(&stored), Some(merged.page(page)));
        }
    }

    /// An older file with `documentOverrides` (schema 1 or 2) still loads its general
    /// preferences, which take nothing from `documentOverrides`.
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

    const BOOK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn saved_with(entry: Value) -> Saved {
        decode(
            &serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "settings": {"binarization": "wolf"},
                "documentOverrides": {BOOK: entry},
            }))
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_document_starts_with_what_the_old_app_saved_for_its_bytes() {
        let saved = saved_with(json!({
            "lastUsedAtMs": 5,
            "marginsMm": {"leftMm": 2, "topMm": 3, "rightMm": 4, "bottomMm": 5},
            "layoutMode": "force-two-page",
            "outputMode": "grayscale",
            "pageOverrideDefaults": {"rotationDegrees": 0, "layoutOverride": "auto",
                "excluded": false, "manualSplit": null, "manualSkewDegrees": 1.5},
            "overrides": {
                "2": {"rotationDegrees": 90, "layoutOverride": "spread", "excluded": false,
                    "manualSplit": {"xNormalized": 0.494, "rotationDegrees": 90},
                    "manualContentBoxes": {"left": {"xNormalized": 0.1, "yNormalized": 0.1,
                        "widthNormalized": 0.3, "heightNormalized": 0.8, "rotationDegrees": 90}}},
                "5": {"rotationDegrees": 0, "layoutOverride": "auto", "excluded": true,
                    "manualSplit": null},
            },
        }));
        assert!(saved.has_documents());
        let options = saved
            .document_options(&BOOK.to_uppercase())
            .expect("the entry fits");
        assert_eq!(options.binarization, Binarization::Wolf);
        assert_eq!(options.margins_mm.right_mm, 4.0);
        assert_eq!(options.layout_mode, LayoutMode::ForceTwoPage);
        assert_eq!(options.output_mode, OutputMode::Grayscale);
        assert_eq!(options.page(1).manual_skew_degrees, Some(1.5));
        let turned = options.page(2);
        assert_eq!(turned.rotation_degrees, 90);
        assert_eq!(turned.manual_split.unwrap().x_normalized, 0.494);
        assert_eq!(
            turned.manual_content_boxes.left.unwrap().width_normalized,
            0.3
        );
        assert!(options.page(5).excluded);
        assert!(saved.document_options(&"b".repeat(64)).is_none());
    }

    #[test]
    fn a_damaged_entry_is_not_used() {
        let page = |changed: Value| {
            let mut page = json!({"rotationDegrees": 0, "layoutOverride": "auto",
                "excluded": true, "manualSplit": null});
            for (key, value) in changed.as_object().unwrap() {
                page[key] = value.clone();
            }
            page
        };
        let good = page(json!({}));
        let clean =
            saved_with(json!({"lastUsedAtMs": 5, "overrides": {"1": good}})).document_read(BOOK);
        assert!(
            clean
                .options
                .as_ref()
                .is_some_and(|opts| opts.page(1).excluded)
        );
        assert!(clean.unreadable.is_empty());

        // Whole-entry structural damage cannot be merged losslessly: reject on read and refuse write.
        for bad in [
            json!("text"),
            json!({"overrides": {"1": good}}),
            json!({"lastUsedAtMs": 5, "overrides": []}),
        ] {
            let mut saved = saved_with(bad.clone());
            let read = saved.document_read(BOOK);
            assert!(read.options.is_none(), "{bad}");
            assert!(read.unreadable.other, "{bad}");
            assert!(read.is_whole_unreadable(), "{bad}");
            let before = saved.other_blocks[DOCUMENTS].get().to_owned();
            let mut edited = Options::default();
            edited.edit_page(3, |p| p.excluded = true);
            assert_eq!(
                saved.record_document(BOOK, &edited, None, None, 10.0),
                RecordResult::Unreadable,
                "{bad}"
            );
            assert_eq!(saved.other_blocks[DOCUMENTS].get(), before, "{bad}");
        }

        // Non-page override keys are skipped and flagged without hiding valid pages.
        let zero =
            saved_with(json!({"lastUsedAtMs": 5, "overrides": {"0": good}})).document_read(BOOK);
        assert!(
            zero.options
                .as_ref()
                .is_some_and(|o| o.page_overrides.is_empty())
        );
        assert!(zero.unreadable.other);
        assert!(zero.unreadable.pages.is_empty());

        let extra_key = saved_with(json!({"lastUsedAtMs": 5, "overrides": {"1": good, "x": good}}))
            .document_read(BOOK);
        assert!(
            extra_key
                .options
                .as_ref()
                .is_some_and(|o| o.page(1).excluded)
        );
        assert!(extra_key.unreadable.other);
        assert!(extra_key.unreadable.pages.is_empty());

        // One unreadable page entry must not hide the good choices of other pages.
        for changed in [
            json!({"rotationDegrees": 45}),
            json!({"manualSkewDegrees": 40}),
            json!({"manualSplit": {"xNormalized": 0.5, "rotationDegrees": 90}}),
            json!({"manualSplit": {"xNormalized": 1.5, "rotationDegrees": 0}}),
            json!({"manualContentBoxes": {"full": {"xNormalized": 0.9, "yNormalized": 0.0,
                "widthNormalized": 0.5, "heightNormalized": 0.5, "rotationDegrees": 0}}}),
            json!({"manualZones": {"picture": [], "fill": [{"points": [], "rotationDegrees": 0}]}}),
            json!({"marginsMm": {"leftMm": -1, "topMm": 0, "rightMm": 0, "bottomMm": 0}}),
        ] {
            let entry = json!({"lastUsedAtMs": 5, "overrides": {"1": good, "2": page(changed)}});
            let read = saved_with(entry.clone()).document_read(BOOK);
            let options = read.options.expect("good page 1 must survive");
            assert!(options.page(1).excluded, "{entry}");
            assert!(!options.page(2).excluded, "{entry}");
            assert_eq!(read.unreadable.pages, BTreeSet::from([2]), "{entry}");
            assert!(!read.unreadable.other, "{entry}");
        }

        // Damaged pageOverrideDefaults keeps good per-page overrides and reports other damage.
        let bad_defaults = saved_with(json!({
            "lastUsedAtMs": 5,
            "pageOverrideDefaults": {"rotationDegrees": 45},
            "overrides": {"1": good},
        }))
        .document_read(BOOK);
        assert!(
            bad_defaults
                .options
                .as_ref()
                .is_some_and(|o| o.page(1).excluded)
        );
        assert!(bad_defaults.unreadable.other);
        assert!(bad_defaults.unreadable.pages.is_empty());
        assert!(!Saved::default().has_documents());
    }

    #[test]
    fn unreadable_page_entry_stays_untouched_until_that_page_is_replaced() {
        let dir = scratch("partial-unreadable-page");
        let file = dir.join("book.pdf");
        std::fs::write(&file, b"book").unwrap();
        let sha256 = crate::preview_cache::hash_file(&file).unwrap();
        let raw_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let raw_page_4 = r#"{ "manualSkewDegrees":  40.0 }"#;
        let raw_defaults = r#"{ "rotationDegrees": 33,  "futureDefault": true }"#;
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{sha256}":{{"lastUsedAtMs":5,"pageOverrideDefaults":{raw_defaults},"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_page_2},"4":{raw_page_4}}}}}}}}}"#
            ),
        )
        .unwrap();

        let loaded = load(&dir, 10.0).unwrap();
        let read = loaded.document_read(&sha256);
        let base = read.options.expect("good page 1 must load");
        assert!(base.page(1).excluded);
        assert!(!base.page(2).excluded);
        assert_eq!(read.unreadable.pages, BTreeSet::from([2, 4]));
        assert!(read.unreadable.other);

        // Editing page 3 preserves page 1, raw page 2, raw page 4, and raw pageOverrideDefaults.
        let mut edited = base.clone();
        edited.edit_page(3, |p| p.excluded = true);
        let mut doc = DocumentWrite {
            path: file.clone(),
            file: FileId::of(&file).unwrap(),
            sha256: Some(sha256.clone()),
            content: None,
            options: edited.clone(),
            base: Some(base.clone()),
        };
        write_document(&dir, &doc, 20.0).unwrap().unwrap();
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains(raw_page_2), "{text}");
        assert!(text.contains(raw_page_4), "{text}");
        assert!(text.contains(raw_defaults), "{text}");
        let after_edit = load(&dir, 21.0).unwrap().document_read(&sha256);
        let after_opts = after_edit.options.unwrap();
        assert!(after_opts.page(1).excluded);
        assert!(after_opts.page(3).excluded);
        assert_eq!(after_edit.unreadable.pages, BTreeSet::from([2, 4]));

        // Resetting all readable pages still keeps the raw unreadable entries intact.
        doc.base = Some(edited);
        doc.options = Options::default();
        write_document(&dir, &doc, 30.0).unwrap().unwrap();
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains(raw_page_2), "{text}");
        assert!(text.contains(raw_page_4), "{text}");
        assert!(text.contains(raw_defaults), "{text}");

        // Making a new valid choice for page 2 replaces ONLY page 2; page 4 and defaults stay raw.
        let mut replace_p2 = Options::default();
        replace_p2.edit_page(2, |p| p.rotate_to(90));
        doc.base = Some(Options::default());
        doc.options = replace_p2;
        write_document(&dir, &doc, 40.0).unwrap().unwrap();
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(!text.contains(raw_page_2), "{text}");
        assert!(text.contains(raw_page_4), "{text}");
        assert!(text.contains(raw_defaults), "{text}");
        let after_replace = load(&dir, 41.0).unwrap().document_read(&sha256);
        let replaced_opts = after_replace.options.unwrap();
        assert_eq!(replaced_opts.page(2).rotation_degrees, 90);
        assert_eq!(after_replace.unreadable.pages, BTreeSet::from([4]));
        assert!(after_replace.unreadable.other);

        // A whole-unreadable entry refuses overwrite and leaves the file untouched.
        let broken = format!(
            r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{sha256}":{{"lastUsedAtMs":5,"overrides":[]}}}}}}"#
        );
        std::fs::write(path(&dir), &broken).unwrap();
        assert_eq!(
            write_document(&dir, &doc, 50.0).unwrap(),
            Err(NotStored::Failed)
        );
        assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), broken);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_documents_choices_come_back_and_other_entries_stay_as_they_are() {
        let dir = scratch("documents");
        let foreign = r#"{"lastUsedAtMs":  9.0, "future": [1e2]}"#;
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion": 2, "settings": {{}}, "documentOverrides": {{"{}": {foreign}}}}}"#,
                "b".repeat(64)
            ),
        )
        .unwrap();
        let file = dir.join("book.pdf");
        std::fs::write(&file, b"book").unwrap();
        let sha256 = crate::preview_cache::hash_file(&file).unwrap();
        let mut options = Options {
            margins_mm: Margins::all(9.0),
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        options.edit_page(4, |page| page.rotate_to(90));
        let mut document = DocumentWrite {
            file: FileId::of(&file).unwrap(),
            path: file.clone(),
            sha256: None,
            content: None,
            options: options.clone(),
            base: Some(Options::default()),
        };
        let stored = write_document(&dir, &document, 10.0).unwrap().unwrap();
        assert_eq!(stored.file, document.file);
        assert_eq!(stored.sha256, sha256);
        assert_eq!(stored.previous, None);
        assert!(!stored.has_unreadable);
        assert!(stored.raw_entry.is_some());
        let saved = load(&dir, 11.0).unwrap();
        assert_eq!(saved.document_options(&sha256), Some(options.clone()));
        assert_eq!(saved.preferences, Options::default());
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains(foreign), "{text}");

        // Back at the preferences, the document keeps no entry.
        document.base = Some(options);
        document.options = Options::default();
        write_document(&dir, &document, 12.0).unwrap().unwrap();
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(!text.contains(&sha256));
        assert!(text.contains(foreign));

        // A file replaced since is not the document the choices were made for, even with the same
        // size and time.
        document.options.layout_mode = LayoutMode::ForceSingle;
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let next = dir.join("next.pdf");
        std::fs::write(&next, b"look").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&next)
            .unwrap()
            .set_modified(time)
            .unwrap();
        std::fs::rename(&next, &file).unwrap();
        assert_eq!(
            crate::engine::file_revision(&file).unwrap(),
            document.file.revision
        );
        assert_eq!(
            write_document(&dir, &document, 14.0).unwrap(),
            Err(NotStored::FileChanged)
        );
        assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_later_read_accepts_whatever_was_written() {
        let now = 10.0;
        let read = |saved: &Saved| saved.document_options(BOOK);
        let mut options = Options::default();
        options.edit_page(1, |page| page.excluded = true);
        let good = options.clone();
        // A page that a read would refuse does not take the others with it.
        options.edit_page(2, |page| {
            page.manual_split = Some(Split {
                x_normalized: 0.5,
                rotation_degrees: 90,
            });
        });
        let mut saved = Saved::default();
        saved.record_document(BOOK, &options, None, None, now);
        assert_eq!(read(&saved), Some(good));

        // As many pages as a read accepts.
        let mut most = Options::default();
        for page in 1..=DOCUMENT_MAX_PAGES as u32 {
            most.edit_page(page, |page| page.excluded = true);
        }
        assert_eq!(
            saved.record_document(BOOK, &most, None, None, now),
            RecordResult::Stored
        );
        assert_eq!(read(&saved), Some(most));
    }

    #[test]
    fn a_turn_of_all_pages_keeps_what_another_copy_chose_for_one() {
        let base = Options::default();
        let mut loaded = base.clone();
        loaded.edit_page(3, |page| page.layout_override = PageLayout::Spread);
        let mut edited = base.clone();
        edited.page_override_defaults.rotate_to(90);
        let merged = merge_edits(&base, &loaded, &edited);
        assert_eq!(merged.page(2).rotation_degrees, 90);
        assert_eq!(merged.page(3).rotation_degrees, 90);
        assert_eq!(merged.page(3).layout_override, PageLayout::Spread);
    }

    #[test]
    fn a_file_rewritten_in_place_with_its_old_time_is_not_the_one_that_was_opened() {
        let dir = scratch("rewritten");
        let file = dir.join("book.pdf");
        std::fs::write(&file, b"book").unwrap();
        let opened = FileId::of(&file).unwrap();
        let (_, sha256) = hash_unchanged(&file, &opened, None, None).unwrap();
        let published = FileId {
            version: witness::path_fact(&file).unwrap(),
            ..opened.clone()
        };
        assert_eq!(hash_unchanged(&file, &published, None, None), None);
        // Systems stamp a change with a clock that ticks every few milliseconds.
        let tick = || std::thread::sleep(std::time::Duration::from_millis(50));

        // Only the time of the last change moves: the content decides, once its hash is known.
        tick();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let put_time_back = || {
            let file = std::fs::File::options().write(true).open(&file).unwrap();
            file.set_modified(time).unwrap();
        };
        put_time_back();
        assert_ne!(FileId::of(&file).unwrap(), opened);
        assert_eq!(hash_unchanged(&file, &opened, None, None), None);
        for file_id in [&opened, &published] {
            assert_eq!(
                hash_unchanged(&file, file_id, Some(&sha256), None),
                Some((FileId::of(&file).unwrap(), sha256.clone()))
            );
        }

        tick();
        std::fs::write(&file, b"look").unwrap();
        put_time_back();
        assert_eq!(
            crate::engine::file_revision(&file).unwrap(),
            opened.revision
        );
        assert_eq!(hash_unchanged(&file, &opened, None, None), None);
        assert_eq!(hash_unchanged(&file, &opened, Some(&sha256), None), None);
        assert_eq!(hash_unchanged(&file, &published, Some(&sha256), None), None);

        // What was read at open tells a touched file, whose hash is not known yet, from this one.
        let content = |bytes: &[u8]| {
            std::fs::write(dir.join("other"), bytes).unwrap();
            let content = witness::content_of_path(&dir.join("other"), bytes.len() as u64);
            OpenedContent::Whole(content.unwrap())
        };
        let (book, look) = (content(b"book"), content(b"look"));
        assert_eq!(hash_unchanged(&file, &opened, None, Some(&book)), None);
        assert!(hash_unchanged(&file, &opened, None, Some(&look)).is_some());

        // A sync program puts the same bytes in its place, under another time and file number.
        std::fs::write(dir.join("synced"), b"look").unwrap();
        std::fs::rename(dir.join("synced"), &file).unwrap();
        let synced = FileId::of(&file).unwrap();
        assert_ne!(synced.revision, opened.revision);
        let look_sha256 = crate::preview_cache::hash_file(&file).unwrap();
        for (known, read) in [(Some(&look_sha256), None), (None, Some(&look))] {
            assert_eq!(
                hash_unchanged(&file, &opened, known, read),
                Some((synced.clone(), look_sha256.clone()))
            );
        }
        // Other bytes of the same size stay another file, and so does one of which nothing is known.
        for (known, read) in [(Some(&sha256), None), (None, Some(&book)), (None, None)] {
            assert_eq!(hash_unchanged(&file, &opened, known, read), None);
        }

        // A document that never learned what it opened trusts no file.
        let unknown = FileId {
            version: None,
            ..FileId::of(&file).unwrap()
        };
        assert_eq!(hash_unchanged(&file, &unknown, Some(&sha256), None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_whose_last_change_is_not_told_is_known_by_its_content() {
        use crate::store::drill::testing as hooks;
        let dir = scratch("change-not-told");
        let file = dir.join("book.pdf");
        std::fs::write(&file, b"book").unwrap();
        hooks::on("change-time", || Err(std::io::Error::other("not told")));
        let opened = FileId::of(&file).unwrap();
        let (_, sha256) =
            hash_unchanged(&file, &opened, None, None).expect("choices can be stored here");
        assert_eq!(
            hash_unchanged(&file, &opened, Some(&sha256), None),
            Some((opened.clone(), sha256.clone()))
        );
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, b"look").unwrap();
        let written = std::fs::File::options().write(true).open(&file).unwrap();
        written.set_modified(time).unwrap();
        drop(written);
        assert_eq!(
            FileId::of(&file).unwrap(),
            opened,
            "nothing tells the change"
        );
        assert_eq!(hash_unchanged(&file, &opened, Some(&sha256), None), None);
        hooks::clear();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_wrong_clock_costs_no_book_its_choices() {
        const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
        let options = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        let book = |i: usize| format!("{i:064x}");
        let has = |saved: &Saved, i| saved.document_entry(&book(i)).is_some();
        let normal = 20_000.0 * DAY_MS;

        let mut saved = Saved::default();
        assert_eq!(
            saved.record_document(&book(0), &options, None, None, normal),
            RecordResult::Stored
        );
        assert_eq!(
            saved.record_document(&book(1), &options, None, None, normal + 200.0 * DAY_MS),
            RecordResult::Stored
        );
        assert!(has(&saved, 0), "a clock 200 days ahead");
        assert_eq!(
            saved.record_document(&book(0), &options, None, None, normal + 1.0),
            RecordResult::Stored
        );
        assert!(has(&saved, 0) && has(&saved, 1), "the clock put right");

        // Room is made in the order of use, whatever the clock said: book 1 is now the oldest, and
        // book 2, written while the clock stood at 1970, is not.
        for i in 2..MAX_DOCUMENTS {
            let clock = if i == 2 { 0.0 } else { normal + i as f64 };
            assert_eq!(
                saved.record_document(&book(i), &options, None, None, clock),
                RecordResult::Stored
            );
        }
        for (next, oldest) in [(MAX_DOCUMENTS, 1), (MAX_DOCUMENTS + 1, 0)] {
            assert!(has(&saved, oldest) && has(&saved, 2));
            assert_eq!(
                saved.record_document(&book(next), &options, None, None, normal + next as f64),
                RecordResult::Stored
            );
            assert!(!has(&saved, oldest) && has(&saved, 2), "{next}");
        }
    }

    #[test]
    fn old_entries_make_room_and_unreadable_ones_stay() {
        let options = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        let count = |saved: &Saved| {
            serde_json::from_str::<Unknown>(saved.other_blocks[DOCUMENTS].get())
                .unwrap()
                .len()
        };
        let mut saved =
            decode(br#"{"schemaVersion": 2, "settings": {}, "documentOverrides": {"odd": 1}}"#)
                .unwrap();
        for i in 0..60u32 {
            saved.record_document(&format!("{i:064x}"), &options, None, None, f64::from(i));
        }
        assert_eq!(count(&saved), MAX_DOCUMENTS);
        assert!(saved.document_options(&format!("{:064x}", 10)).is_none());
        assert!(saved.document_options(&format!("{:064x}", 11)).is_some());
        assert!(saved.other_blocks[DOCUMENTS].get().contains("odd"));
    }

    #[test]
    fn eviction_never_removes_entries_with_unreadable_parts_and_refuses_when_full() {
        let dir = scratch("eviction-unreadable-protection");
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let book = |i: usize| format!("{i:064x}");

        // 50 entries: oldest (book 0) has a readable page 1 plus an unreadable page 2; books 1..50
        // are fully readable. Adding book 50 must keep book 0 and evict book 1 instead.
        let mut map = serde_json::Map::new();
        map.insert(
            book(0),
            serde_json::from_str(&format!(
                r#"{{"lastUsedAtMs":0,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2}}}}}"#
            ))
            .unwrap(),
        );
        for i in 1..MAX_DOCUMENTS {
            map.insert(
                book(i),
                json!({"lastUsedAtMs": i as f64, "layoutMode": "force-single"}),
            );
        }
        let mut saved = decode(
            &serde_json::to_vec(
                &json!({"schemaVersion": 2, "settings": {}, "documentOverrides": map}),
            )
            .unwrap(),
        )
        .unwrap();
        let options = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        assert_eq!(
            saved.record_document(&book(MAX_DOCUMENTS), &options, None, None, 100.0),
            RecordResult::Stored
        );
        assert!(
            saved.document_entry(&book(0)).is_some(),
            "unreadable entry must not be evicted"
        );
        assert!(
            saved.document_entry(&book(1)).is_none(),
            "oldest readable entry makes room"
        );
        assert!(saved.document_entry(&book(MAX_DOCUMENTS)).is_some());

        // When all 50 entries contain an unreadable part, a 51st write is refused with NoRoom /
        // NotStored::Failed and leaves every existing entry untouched on disk.
        let mut all_unreadable = serde_json::Map::new();
        for i in 0..MAX_DOCUMENTS {
            all_unreadable.insert(
                book(i),
                serde_json::from_str(&format!(
                    r#"{{"lastUsedAtMs":{i},"overrides":{{"2":{raw_bad_page_2}}}}}"#
                ))
                .unwrap(),
            );
        }
        let full_json = serde_json::to_string(
            &json!({"schemaVersion": 2, "settings": {}, "documentOverrides": all_unreadable}),
        )
        .unwrap();
        std::fs::write(path(&dir), &full_json).unwrap();
        let file = dir.join("book-51.pdf");
        std::fs::write(&file, b"book-51").unwrap();
        let doc = DocumentWrite {
            path: file.clone(),
            file: FileId::of(&file).unwrap(),
            sha256: None,
            content: None,
            options,
            base: None,
        };
        assert_eq!(
            write_document(&dir, &doc, 200.0).unwrap(),
            Err(NotStored::Failed)
        );
        assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), full_json);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn carried_unreadable_parts_map_moved_pages_and_keep_deleted_pages_under_old_number() {
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let raw_bad_page_3 = r#"{ "manualSkewDegrees":  40.0 }"#;
        let source = format!("{:064x}", 1);
        let dest = format!("{:064x}", 2);
        let mut saved = decode(
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{source}":{{"lastUsedAtMs":5,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2},"3":{raw_bad_page_3}}}}}}}}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        // Move page 1 (0-based 0) to end -> [2, 3, 1], then delete page 2 (which was old page 3) -> [2, 1].
        let changes = vec![
            (
                PageMap::move_pages(3, &[0], 3).unwrap(),
                crate::scan::review::Carried::default(),
            ),
            (
                PageMap::delete(3, &[1]).unwrap(),
                crate::scan::review::Carried::default(),
            ),
        ];
        let carried = saved.extract_carried_unreadable(&source, &changes);
        let mut dest_options = Options::default();
        dest_options.edit_page(2, |p| p.excluded = true);
        assert_eq!(
            saved.record_document(&dest, &dest_options, Some(&carried), Some(&source), 20.0),
            RecordResult::Stored
        );
        assert!(
            saved.document_entry(&source).is_none(),
            "superseded source entry is removed in the same write"
        );
        let raw_dest = saved.other_blocks[DOCUMENTS].get().to_owned();
        assert_eq!(raw_dest.matches(raw_bad_page_2).count(), 1, "{raw_dest}");
        assert_eq!(raw_dest.matches(raw_bad_page_3).count(), 1, "{raw_dest}");
        let read = saved.document_read(&dest);
        assert!(read.options.as_ref().unwrap().page(2).excluded);
        assert_eq!(read.unreadable.pages, BTreeSet::from([1]));
        assert!(read.unreadable.other);
        let dest_entry = saved.document_entry(&dest).unwrap();
        assert_eq!(dest_entry[UNREADABLE_OVERRIDES][0]["page"], json!(3));
    }

    #[test]
    fn repeated_saves_move_damaged_entry_leaving_one_and_healthy_book_stores() {
        let dir = scratch("sixty-saves-move");
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let pdf = dir.join("damaged.pdf");
        std::fs::write(&pdf, b"save-0").unwrap();
        let mut prev_hash = crate::preview_cache::hash_file(&pdf).unwrap();
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{prev_hash}":{{"lastUsedAtMs":1,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2}}}}}}}}}"#
            ),
        )
        .unwrap();

        let mut options = Options::default();
        options.edit_page(1, |p| p.excluded = true);
        let mut expected_raw = load(&dir, 5.0).unwrap().raw_document_entry(&prev_hash);
        for step in 1..=60usize {
            std::fs::write(&pdf, format!("save-{step}")).unwrap();
            let file_id = FileId::of(&pdf).unwrap();
            let carry = CarryUnreadableFrom {
                sources: vec![CarryUnreadableSource {
                    sha256: prev_hash.clone(),
                    changes: Vec::new(),
                    expected_raw: expected_raw.clone(),
                    source_base: None,
                }],
            };
            let outcome = write_document_with(
                &dir,
                &pdf,
                &file_id,
                None,
                None,
                10.0 + step as f64,
                |_, _| {
                    PrepareDocumentWrite::Write(
                        Box::new(PreparedDocumentWrite {
                            options: options.clone(),
                            base: None,
                            uncertain: Vec::new(),
                            carry_unreadable: Some(carry.clone()),
                        }),
                        (),
                    )
                },
                |(), _| {},
            );
            let DocumentWriteOutcome::Stored(stored) = outcome else {
                panic!("save {step} must store cleanly");
            };
            assert!(stored.has_unreadable);
            prev_hash = stored.sha256;
            expected_raw = stored.raw_entry;
        }

        let text = std::fs::read_to_string(path(&dir)).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        let docs = parsed["documentOverrides"].as_object().unwrap();
        assert_eq!(docs.len(), 1, "60 saves must leave only 1 entry: {text}");
        assert!(docs.contains_key(&prev_hash));
        assert_eq!(text.matches(raw_bad_page_2).count(), 1, "{text}");

        // An unrelated healthy book stores cleanly alongside the single moved entry.
        let healthy = dir.join("healthy.pdf");
        std::fs::write(&healthy, b"healthy-book").unwrap();
        let mut healthy_options = Options::default();
        healthy_options.edit_page(1, |p| p.rotation_degrees = 90);
        let healthy_doc = DocumentWrite {
            path: healthy.clone(),
            file: FileId::of(&healthy).unwrap(),
            sha256: None,
            content: None,
            options: healthy_options.clone(),
            base: None,
        };
        let stored = write_document(&dir, &healthy_doc, 100.0).unwrap().unwrap();
        let reloaded = load(&dir, 101.0).unwrap();
        assert_eq!(
            reloaded.document_options(&stored.sha256),
            Some(healthy_options)
        );
        let damaged_read = reloaded.document_read(&prev_hash);
        assert!(damaged_read.options.as_ref().unwrap().page(1).excluded);
        assert_eq!(damaged_read.unreadable.pages, BTreeSet::from([2]));
        assert!(!damaged_read.unreadable.other);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn delete_and_undo_before_save_restores_raw_unreadable_page_through_carried() {
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let source = format!("{:064x}", 11);
        let dest = format!("{:064x}", 12);
        let mut saved = decode(
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{source}":{{"lastUsedAtMs":5,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2}}}}}}}}}"#
            )
            .as_bytes(),
        )
        .unwrap();

        let mut review = crate::scan::review::Review::default();
        let delete = PageMap::delete(3, &[1]).unwrap();
        let c1 = review.moved(&delete, Some(7));
        let undo = delete.invert();
        let c2 = review.moved(&undo, Some(7));
        let changes = vec![(delete, c1), (undo, c2)];

        let carried = saved.extract_carried_unreadable(&source, &changes);
        assert!(
            carried.unmapped.is_empty(),
            "undone page must restore to overrides instead of unmapped"
        );
        let mut dest_options = Options::default();
        dest_options.edit_page(1, |p| p.excluded = true);
        assert_eq!(
            saved.record_document(&dest, &dest_options, Some(&carried), Some(&source), 20.0),
            RecordResult::Stored
        );
        assert!(saved.document_entry(&source).is_none());
        let dest_entry = saved.document_entry(&dest).unwrap();
        assert!(dest_entry.get(UNREADABLE_OVERRIDES).is_none());
        assert!(dest_entry["overrides"]["2"].is_object());
        let read = saved.document_read(&dest);
        assert!(read.options.as_ref().unwrap().page(1).excluded);
        assert_eq!(read.unreadable.pages, BTreeSet::from([2]));
        assert!(!read.unreadable.other);
        assert_eq!(
            saved.other_blocks[DOCUMENTS]
                .get()
                .matches(raw_bad_page_2)
                .count(),
            1
        );
    }

    #[test]
    fn destination_with_own_damaged_field_keeps_all_raw_values_without_duplicates() {
        let dir = scratch("dest-own-damaged");
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let raw_src_defaults = r#"{ "rotationDegrees": 15 }"#;
        let raw_dst_defaults = r#"{ "rotationDegrees": 30 }"#;
        let raw_src_extra = r#"{ "custom": "from-source" }"#;
        let raw_dst_extra = r#"{ "custom": "from-dest" }"#;

        // 1. Destination has malformed non-array `unreadableOverrides`, while source needs to
        // store a deleted unreadable page as unmapped: source stays untouched and raw data exists
        // once (never duplicated into destination).
        let src_pdf = dir.join("src.pdf");
        let dst_pdf = dir.join("dst.pdf");
        std::fs::write(&src_pdf, b"source-bytes").unwrap();
        std::fs::write(&dst_pdf, b"dest-bytes-malformed").unwrap();
        let src_hash = crate::preview_cache::hash_file(&src_pdf).unwrap();
        let dst_hash = crate::preview_cache::hash_file(&dst_pdf).unwrap();
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{src_hash}":{{"lastUsedAtMs":5,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2}}}}},"{dst_hash}":{{"lastUsedAtMs":6,"unreadableOverrides":"not-an-array"}}}}}}"#
            ),
        )
        .unwrap();
        let expected_raw = load(&dir, 10.0).unwrap().raw_document_entry(&src_hash);
        let mut dst_options = Options::default();
        dst_options.edit_page(1, |p| p.excluded = true);
        let delete_p2 = vec![(
            PageMap::delete(3, &[1]).unwrap(),
            crate::scan::review::Carried::default(),
        )];
        let outcome = write_document_with(
            &dir,
            &dst_pdf,
            &FileId::of(&dst_pdf).unwrap(),
            None,
            None,
            20.0,
            |_, _| {
                PrepareDocumentWrite::Write(
                    Box::new(PreparedDocumentWrite {
                        options: dst_options.clone(),
                        base: None,
                        uncertain: Vec::new(),
                        carry_unreadable: Some(CarryUnreadableFrom {
                            sources: vec![CarryUnreadableSource {
                                sha256: src_hash.clone(),
                                changes: delete_p2.clone(),
                                expected_raw: expected_raw.clone(),
                                source_base: None,
                            }],
                        }),
                    }),
                    (),
                )
            },
            |(), _| {},
        );
        assert!(matches!(outcome, DocumentWriteOutcome::Stored(_)));
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        let docs = parsed["documentOverrides"].as_object().unwrap();
        assert!(docs.contains_key(&src_hash), "source must stay: {text}");
        assert_eq!(
            docs[&dst_hash]["unreadableOverrides"],
            json!("not-an-array")
        );
        assert!(docs[&dst_hash]["overrides"]["1"]["excluded"] == json!(true));
        assert_eq!(
            text.matches(raw_bad_page_2).count(),
            1,
            "raw value must exist once: {text}"
        );

        // 2. Destination has conflicting unreadable `pageOverrideDefaults` and conflicting
        // non-page override key `"extra"`, with no malformed `unreadableOverrides`: both source
        // and destination raw values are accounted for separately in destination and source moves.
        std::fs::write(&dst_pdf, b"dest-bytes-conflict").unwrap();
        let dst2_hash = crate::preview_cache::hash_file(&dst_pdf).unwrap();
        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{src_hash}":{{"lastUsedAtMs":5,"pageOverrideDefaults":{raw_src_defaults},"overrides":{{"extra":{raw_src_extra}}}}},"{dst2_hash}":{{"lastUsedAtMs":6,"pageOverrideDefaults":{raw_dst_defaults},"overrides":{{"extra":{raw_dst_extra}}}}}}}}}"#
            ),
        )
        .unwrap();
        let expected_raw = load(&dir, 30.0).unwrap().raw_document_entry(&src_hash);
        let outcome = write_document_with(
            &dir,
            &dst_pdf,
            &FileId::of(&dst_pdf).unwrap(),
            None,
            None,
            40.0,
            |_, _| {
                PrepareDocumentWrite::Write(
                    Box::new(PreparedDocumentWrite {
                        options: Options::default(),
                        base: None,
                        uncertain: Vec::new(),
                        carry_unreadable: Some(CarryUnreadableFrom {
                            sources: vec![CarryUnreadableSource {
                                sha256: src_hash.clone(),
                                changes: Vec::new(),
                                expected_raw: expected_raw.clone(),
                                source_base: None,
                            }],
                        }),
                    }),
                    (),
                )
            },
            |(), _| {},
        );
        assert!(matches!(outcome, DocumentWriteOutcome::Stored(_)));
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        let docs = parsed["documentOverrides"].as_object().unwrap();
        assert!(
            !docs.contains_key(&src_hash),
            "moved when all accounted: {text}"
        );
        for raw in [
            raw_src_defaults,
            raw_dst_defaults,
            raw_src_extra,
            raw_dst_extra,
        ] {
            assert_eq!(text.matches(raw).count(), 1, "missing/dup {raw} in {text}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_copy_changing_source_between_prepare_and_lock_keeps_source_and_newer_choice() {
        let dir = scratch("second-copy-race");
        let raw_bad_page_2 = r#"{ "rotationDegrees": 45,  "future": [1e2] }"#;
        let copy_a = dir.join("copy-a.pdf");
        let copy_b = dir.join("copy-b.pdf");
        let saved_a = dir.join("saved-a.pdf");
        std::fs::write(&copy_a, b"identical-book").unwrap();
        std::fs::write(&copy_b, b"identical-book").unwrap();
        std::fs::write(&saved_a, b"identical-book-saved").unwrap();
        let shared_hash = crate::preview_cache::hash_file(&copy_a).unwrap();
        let saved_hash = crate::preview_cache::hash_file(&saved_a).unwrap();

        std::fs::write(
            path(&dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{shared_hash}":{{"lastUsedAtMs":5,"overrides":{{"1":{{"rotationDegrees":0,"layoutOverride":"auto","excluded":true,"manualSplit":null}},"2":{raw_bad_page_2}}}}}}}}}"#
            ),
        )
        .unwrap();

        // Copy A prepares its transfer snapshot before lock.
        let expected_raw = load(&dir, 10.0).unwrap().raw_document_entry(&shared_hash);

        // Before Copy A acquires WRITE, Copy B changes a readable choice (excludes page 3) on the
        // shared hash.
        let mut copy_b_options = load(&dir, 11.0)
            .unwrap()
            .document_options(&shared_hash)
            .unwrap();
        copy_b_options.edit_page(3, |p| p.excluded = true);
        let b_write = DocumentWrite {
            path: copy_b.clone(),
            file: FileId::of(&copy_b).unwrap(),
            sha256: Some(shared_hash.clone()),
            content: None,
            options: copy_b_options,
            base: None,
        };
        assert!(write_document(&dir, &b_write, 12.0).unwrap().is_ok());

        // Copy A now acquires WRITE, reads the source entry again from the locked snapshot, and
        // attempts the move with its earlier `expected_raw`.
        let outcome = write_document_with(
            &dir,
            &saved_a,
            &FileId::of(&saved_a).unwrap(),
            None,
            None,
            20.0,
            |locked, _| {
                let latest = locked
                    .document_read(&shared_hash)
                    .options
                    .unwrap_or_else(|| locked.preferences.clone());
                PrepareDocumentWrite::Write(
                    Box::new(PreparedDocumentWrite {
                        options: latest,
                        base: None,
                        uncertain: Vec::new(),
                        carry_unreadable: Some(CarryUnreadableFrom {
                            sources: vec![CarryUnreadableSource {
                                sha256: shared_hash.clone(),
                                changes: Vec::new(),
                                expected_raw: expected_raw.clone(),
                                source_base: None,
                            }],
                        }),
                    }),
                    (),
                )
            },
            |(), _| {},
        );
        let DocumentWriteOutcome::Stored(stored) = outcome else {
            panic!("write must store cleanly");
        };
        assert!(!stored.has_unreadable);

        // Source stays on disk with Copy B's newer page 3 choice + the single raw unreadable page;
        // destination gets Copy B's newer readable choice from the locked snapshot and no duplicate
        // raw recovery data.
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        let reloaded = load(&dir, 30.0).unwrap();
        let src_read = reloaded.document_read(&shared_hash);
        assert!(src_read.options.as_ref().unwrap().page(1).excluded);
        assert!(src_read.options.as_ref().unwrap().page(3).excluded);
        assert_eq!(src_read.unreadable.pages, BTreeSet::from([2]));

        let dst_read = reloaded.document_read(&saved_hash);
        assert!(dst_read.options.as_ref().unwrap().page(1).excluded);
        assert!(dst_read.options.as_ref().unwrap().page(3).excluded);
        assert!(dst_read.unreadable.is_empty());
        assert_eq!(
            text.matches(raw_bad_page_2).count(),
            1,
            "raw recovery data must exist once: {text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The file 0.1.637 wrote, and the same one with a `settings` it takes for the defaults.
    #[test]
    fn unusable_settings_of_stable_do_not_cost_the_choices_for_each_document() {
        let written =
            include_str!("../../tests/fixtures/stable-0.1.637/scan-cleanup-settings.json.fixture");
        let dir = scratch("odd-settings");
        let now = 1_798_300_000_000.0;
        let load_with = |settings: Option<Value>| {
            let mut data: Value = serde_json::from_str(written).unwrap();
            match settings {
                Some(settings) => data["settings"] = settings,
                None => drop(data.as_object_mut().unwrap().remove("settings")),
            }
            std::fs::write(path(&dir), data.to_string()).unwrap();
            load(&dir, now).unwrap()
        };
        let stored: Value = serde_json::from_str(written).unwrap();
        let saved = load_with(Some(stored["settings"].clone()));
        assert_eq!(saved.preferences.binarization, Binarization::Wolf);
        for odd in [
            None,
            Some(Value::Null),
            Some(json!("text")),
            Some(json!([])),
        ] {
            let saved = load_with(odd.clone());
            assert_eq!(saved.preferences, Options::default(), "{odd:?}");
            let options = saved.document_options(BOOK);
            assert!(options.is_some(), "{odd:?}");
            let options = options.unwrap();
            assert_eq!(options.layout_mode, LayoutMode::ForceSingle);
            assert!(options.page(3).excluded);
            // The next save writes both.
            save(&dir, &saved).unwrap();
            assert!(load(&dir, now).unwrap().document_options(BOOK).is_some());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON`: what rounding puts just off the page is clipped to it.
    #[test]
    fn a_box_and_a_zone_a_rounding_error_off_the_page_are_clipped() {
        let page = json!({"rotationDegrees": 0, "layoutOverride": "auto", "excluded": false,
            "manualSplit": null,
            "manualContentBoxes": {"full": {"xNormalized": -1e-10, "yNormalized": 0.5,
                "widthNormalized": 1.0000000001, "heightNormalized": 0.5, "rotationDegrees": 0}},
            "manualZones": {"picture": [], "fill": [{"rotationDegrees": 0, "points": [
                {"xNormalized": 0.0, "yNormalized": -1e-10},
                {"xNormalized": 1.0000000001, "yNormalized": 0.0},
                {"xNormalized": 1.0, "yNormalized": 1.0}]}]}});
        let entry = json!({"lastUsedAtMs": 5, "overrides": {"1": page}});
        let options = saved_with(entry).document_options(BOOK);
        assert!(options.is_some());
        let page = options.unwrap().page(1);
        let full = page.manual_content_boxes.get(Half::Full).unwrap();
        assert_eq!((full.x_normalized, full.width_normalized), (0.0, 1.0));
        let points = &page.manual_zones.fill[0].points;
        assert_eq!((points[0].y_normalized, points[1].x_normalized), (0.0, 1.0));
    }

    #[test]
    fn cut_01637_replace_recovers_scan_preferences_and_refuses_unsettleable_journal() {
        let now = 1_798_300_000_000.0;
        // 1. No journal -> defaults.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            load(empty.path(), now).unwrap().preferences,
            Options::default()
        );

        // 2. Cut 0.1.637 replace -> saved preferences restored and journal gone.
        let recovered = tempfile::tempdir().unwrap();
        let file = path(recovered.path());
        let old = br#"{"schemaVersion":2,"settings":{"binarization":"wolf","crop":false},"documentOverrides":{}}"#;
        let staged = br#"{"schemaVersion":2,"settings":{},"documentOverrides":{}}"#;
        let (backup, journal) = crate::store::replace::write_cut_01637_replace(&file, old, staged);
        let loaded = load(recovered.path(), now).unwrap();
        assert_eq!(loaded.preferences.binarization, Binarization::Wolf);
        assert!(!loaded.preferences.crop);
        assert_eq!(std::fs::read(&file).unwrap(), old);
        assert!(!journal.exists());
        assert!(!backup.exists());

        // 3. Unsettleable journal -> Err, update writes nothing, journal kept.
        let blocked = tempfile::tempdir().unwrap();
        let blocked_file = path(blocked.path());
        let (backup, journal) =
            crate::store::replace::write_cut_01637_replace(&blocked_file, old, staged);
        std::fs::remove_file(&backup).unwrap();
        let journal_before = std::fs::read(&journal).unwrap();
        assert!(load(blocked.path(), now).is_err());
        assert!(
            update_patch(
                blocked.path(),
                &GeneralPatch {
                    crop: Some(true),
                    ..Default::default()
                },
                now,
            )
            .is_err()
        );
        assert!(!blocked_file.exists());
        assert_eq!(std::fs::read(&journal).unwrap(), journal_before);
    }
}
