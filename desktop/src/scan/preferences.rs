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
    pilot_edit::{self, OpenedContent},
    store::{fsio, gate, witness},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read as _,
    path::{Path, PathBuf},
};

pub const FILE_NAME: &str = "scan-cleanup-settings.json";
pub const DETECTIONS_FILE_NAME: &str = "scan-detections.json";
pub const ORDER_FILE: &str = "scan-reading-order.json";
const SCHEMA: u64 = 2;
/// Schema 1 predates the `ink` alignment: a stored `top-center` was that era's default.
const PRE_INK_SCHEMA: u64 = 1;

/// The old app's choices per document, under the SHA-256 of its bytes.
const DOCUMENTS: &str = "documentOverrides";
pub(crate) const LEGACY_DETECTION: &str = "pageDetection";
const MAX_DETECTIONS: usize = 3;
/// Cap on the separate `scan-detections.json` cache file (three 512 KiB entries plus overhead).
const MAX_DETECTIONS_BYTES: u64 = 2 * 1024 * 1024;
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
    pending_order: Option<ReadingOrder>,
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
const REPLACED_SETTINGS: [&str; 4] = ["autoDewarpDepth", "marginMm", "despeckle", "readingOrder"];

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
        reading_order: choice(&stored["readingOrder"], d.reading_order),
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
        "thickness": options.thickness,
        "crop": options.crop,
        "matchPageSize": options.match_page_size,
        "pageAlignment": options.page_alignment,
        "marginsMm": options.margins_mm,
        "despeckleLevel": options.despeckle_level,
        "autoDewarp": options.auto_dewarp,
        "skipBlankPages": options.skip_blank_pages,
    });
    if options.reading_order != ReadingOrder::Auto {
        value["readingOrder"] = json!(options.reading_order);
    }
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

/// Older writers always emit LTR, even for a reader who never chose it.
#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct OrderRecord {
    choice: ReadingOrder,
    legacy_rtl: bool,
}

fn order_bytes(profile: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let file = profile.join(ORDER_FILE);
    crate::store::replace::read_recovered(&file, || std::fs::read(&file))
}

pub(crate) fn read_order(profile: &Path) -> std::io::Result<Option<OrderRecord>> {
    order_bytes(profile)?
        .map(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .transpose()
}

/// Decodes only the document-wide scan cleanup preferences from a schema 1 or 2 file.
pub(crate) fn decode_general(value: &Value, record: Option<OrderRecord>) -> Option<Options> {
    let schema = value.get("schemaVersion")?.as_u64()?;
    if schema != SCHEMA && schema != PRE_INK_SCHEMA {
        return None;
    }
    // Anything but an object holds no choice, and each choice has its default.
    let mut options = preferences(&value["settings"], schema == PRE_INK_SCHEMA);
    use ReadingOrder::{Auto, Ltr, Rtl};
    let rtl = options.reading_order == Rtl;
    options.reading_order = match record {
        Some(r) if r.legacy_rtl == rtl => r.choice,
        _ if rtl => Rtl,
        Some(_) => Ltr,
        None => Auto,
    };
    Some(options)
}

/// Decodes a schema 1 or 2 preferences file, keeping what it does not know as it is.
fn decode(bytes: &[u8], record: Option<OrderRecord>) -> Option<Saved> {
    let preferences = decode_general(&serde_json::from_slice(bytes).ok()?, record)?;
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
        pending_order: None,
        other_settings,
        other_blocks,
    })
}

pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE_NAME)
}

pub fn detections_path(profile: &Path) -> PathBuf {
    profile.join(DETECTIONS_FILE_NAME)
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
    // A damaged record leaves only the old reader's direction available.
    let record = read_order(profile).unwrap_or(Some(OrderRecord {
        choice: ReadingOrder::Ltr,
        legacy_rtl: false,
    }));
    match decode(&bytes, record) {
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
    GeneralPatch::reconcile(base, uncertain, edited, &mut merged);
    merge_field!(layout_mode);
    merge_field!(output_mode);
    merge_field!(margins_mm.left_mm);
    merge_field!(margins_mm.top_mm);
    merge_field!(margins_mm.right_mm);
    merge_field!(margins_mm.bottom_mm);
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

// One list for diffing, coalescing edits from a window, and applying them under
// WRITE. An absent field must never replace a newer choice from another window.
macro_rules! general_patch {
    ($($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct GeneralPatch { $(pub $field: Option<$ty>,)+ }

        impl GeneralPatch {
            pub fn diff(before: &Options, after: &Options) -> Self {
                Self { $($field: (before.$field != after.$field).then_some(after.$field),)+ }
            }

            fn reconcile(base: &Options, uncertain: &[Options], edited: &Options, merged: &mut Options) {
                $(if edited.$field != base.$field || uncertain.iter().any(|p| p.$field != base.$field) {
                    merged.$field = edited.$field;
                })+
            }

            pub fn is_empty(&self) -> bool { *self == Self::default() }

            pub fn merge_from(&mut self, newer: &Self) {
                $(self.$field = newer.$field.or(self.$field);)+
            }

            fn apply(&self, saved: &mut Saved) {
                $(if let Some(value) = self.$field { saved.preferences.$field = value; })+
                saved.pending_order = self.reading_order;
            }
        }
    };
}

general_patch! {
    preserve_original_quality: bool,
    binarization: Binarization,
    normalize_illumination: bool,
    reading_order: ReadingOrder,
    thickness: i8,
    crop: bool,
    match_page_size: bool,
    page_alignment: Alignment,
    despeckle_level: Despeckle,
    auto_dewarp: bool,
    auto_dewarp_depth: Option<f64>,
    skip_blank_pages: bool,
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
    ArchiveFailed,
    NoRoom,
    Failed,
}

impl NotStored {
    pub fn detail_key(self) -> &'static str {
        match self {
            Self::FileChanged => "scanCleanup.choicesNotStored.fileChanged",
            Self::TooManyPages => "scanCleanup.choicesNotStored.tooManyPages",
            Self::ArchiveFailed => "scanCleanup.choicesNotStored.archive",
            Self::NoRoom => "scanCleanup.choicesNotStored.noRoom",
            Self::Failed => "scanCleanup.choicesNotStored.failed",
        }
    }
}

/// One document's own choices to write.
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

// A legacy Nightly detection-only entry must never count as a reader's choices on read.
fn detection_only(entry: &Value) -> bool {
    entry.get(LEGACY_DETECTION).is_some()
        && entry.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|key| key == LEGACY_DETECTION || key == "lastUsedAtMs")
        })
}

fn last_used(entry: &RawValue) -> Option<f64> {
    serde_json::from_str::<Value>(entry.get()).ok()?["lastUsedAtMs"].as_f64()
}

/// Strips legacy Nightly `pageDetection` fields from `documentOverrides`, dropping entries that
/// then hold only `lastUsedAtMs` while keeping every real choice and unknown field.
fn strip_legacy_detections(entries: &mut Unknown) -> bool {
    let mut changed = false;
    entries.retain(|_, raw| {
        if !raw.get().contains(LEGACY_DETECTION) {
            return true;
        }
        let Ok(mut fields) = serde_json::from_str::<Unknown>(raw.get()) else {
            return true;
        };
        if fields.remove(LEGACY_DETECTION).is_none() {
            return true;
        }
        changed = true;
        if !fields.keys().any(|field| field != "lastUsedAtMs") {
            return false;
        }
        if let Ok(updated) = serde_json::value::to_raw_value(&fields) {
            *raw = updated;
        }
        true
    });
    changed
}

/// None means absent or wholly unreadable. Some means complete or partial.
#[derive(Default)]
pub struct Choices {
    pub options: Option<Options>,
    pub unreadable: bool,
}

fn archive(profile: &Path, hash: &str, raw: &RawValue) -> std::io::Result<()> {
    use std::{fs, io::Write as _};
    let _write = gate::write()?;
    let dir = profile.join("scan-choices-archive");
    fs::create_dir_all(&dir)?;
    let bytes = raw.get().as_bytes();
    let digest = crate::preview_cache::hash_reader(bytes)?;
    let path = dir.join(format!("{hash}-{digest}.json"));
    match fs::File::create_new(&path) {
        Ok(mut file) => {
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&path)?.is_file() || fs::read(&path)? != bytes {
                return Err(e);
            }
            fs::File::options().write(true).open(&path)?.sync_all()?;
        }
        Err(e) => return Err(e),
    }
    fsio::sync_dir(&dir)?;
    fsio::sync_dir(profile)
}

// Serde accepts unknown fields. A later write must preserve even nested ones.
fn omitted(raw: &Value, known: &Value) -> bool {
    match raw {
        Value::Object(fields) => fields.iter().any(|(k, v)| omitted(v, &known[k])),
        Value::Array(items) => items.iter().enumerate().any(|(i, v)| omitted(v, &known[i])),
        _ => !raw.is_null() && known.is_null(),
    }
}

impl Saved {
    /// Replaces the entry of the document with this SHA-256; one without choices of its own keeps
    /// none. Beyond 50 the entry written longest ago makes room. An entry that cannot be read is
    /// never removed. A page that a later read would refuse is not written, because it would
    /// take the whole entry with it. `false` when there is no room, and nothing has changed.
    fn record_document(&mut self, sha256: &str, options: &Options, now_ms: f64) -> bool {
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
                Err(_) => return false,
            },
        };
        strip_legacy_detections(&mut entries);
        // Unknown choices are preserved in the archive, not copied into the repaired entry.
        let mut entry = serde_json::Map::new();
        entries.retain(|key, _| !key.eq_ignore_ascii_case(sha256));
        for (key, value) in [
            ("overrides", (!pages.is_empty()).then(|| json!(pages))),
            (
                "pageOverrideDefaults",
                (!defaults.is_default() && page_is_valid(defaults)).then(|| json!(defaults)),
            ),
            (
                "marginsMm",
                (options.margins_mm != self.preferences.margins_mm)
                    .then(|| json!(options.margins_mm)),
            ),
            (
                "layoutMode",
                (options.layout_mode != LayoutMode::Auto).then(|| json!(options.layout_mode)),
            ),
            (
                "outputMode",
                (options.output_mode != OutputMode::Auto).then(|| json!(options.output_mode)),
            ),
        ] {
            if let Some(value) = value {
                entry.insert(key.into(), value);
            }
        }
        if !entry.is_empty() {
            // Later than every other entry even if the clock went back, so the times keep the order.
            let used = entries
                .values()
                .filter_map(|entry| last_used(entry))
                .fold(now_ms, |used, other| used.max(other + 1.0));
            entry.insert("lastUsedAtMs".into(), json!(used));
            let Ok(entry) = serde_json::value::to_raw_value(&entry) else {
                return false;
            };
            while entries.len() >= MAX_DOCUMENTS {
                let mut candidates: Vec<_> = entries
                    .iter()
                    .filter_map(|(key, entry)| Some((key.clone(), last_used(entry)?, entry)))
                    .collect();
                candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
                let oldest = candidates
                    .into_iter()
                    .find(|(_, _, raw)| !self.choices(raw).unreadable);
                let Some((oldest, _, _)) = oldest else {
                    return false;
                };
                entries.remove(&oldest);
            }
            entries.insert(sha256.to_ascii_lowercase(), entry);
        }
        let Ok(block) = serde_json::value::to_raw_value(&entries) else {
            return false;
        };
        self.other_blocks.insert(DOCUMENTS.into(), block);
        true
    }

    fn clean_legacy_detections(&mut self) {
        let Some(block) = self.other_blocks.get(DOCUMENTS) else {
            return;
        };
        if !block.get().contains(LEGACY_DETECTION) {
            return;
        }
        let Ok(mut entries) = serde_json::from_str::<Unknown>(block.get()) else {
            return;
        };
        if strip_legacy_detections(&mut entries)
            && let Ok(block) = serde_json::value::to_raw_value(&entries)
        {
            self.other_blocks.insert(DOCUMENTS.into(), block);
        }
    }

    fn matching(&self, hash: &str) -> Vec<Box<RawValue>> {
        self.other_blocks
            .get(DOCUMENTS)
            .and_then(|block| serde_json::from_str::<Unknown>(block.get()).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, raw)| key.eq_ignore_ascii_case(hash).then_some(raw))
            .collect()
    }

    fn preferred(&self, entries: &[Box<RawValue>]) -> Choices {
        entries
            .iter()
            .map(|raw| (self.choices(raw), raw))
            .max_by(|(a, x), (b, y)| {
                let rank = |c: &Choices| (c.options.is_some(), !c.unreadable);
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| last_used(x).partial_cmp(&last_used(y)).unwrap())
            })
            .map(|(read, _)| read)
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn document_entry(&self, sha256: &str) -> Option<Value> {
        serde_json::from_str(self.matching(sha256).first()?.get()).ok()
    }

    /// Whether the old app left choices for any document, so that hashing one can find something.
    pub fn has_documents(&self) -> bool {
        self.other_blocks
            .get(DOCUMENTS)
            .and_then(|block| serde_json::from_str::<Unknown>(block.get()).ok())
            .is_some_and(|entries| !entries.is_empty())
    }

    #[cfg(test)]
    pub fn document_options(&self, sha256: &str) -> Option<Options> {
        self.read_choices(sha256).options
    }

    pub fn read_choices(&self, hash: &str) -> Choices {
        self.preferred(&self.matching(hash))
    }

    fn choices(&self, raw: &RawValue) -> Choices {
        let entry = serde_json::from_str::<Value>(raw.get()).unwrap_or_default();
        if detection_only(&entry) {
            return Choices::default();
        }
        let mut options = self.preferences.clone();
        let mut good = false;
        let fields = [
            "overrides",
            "pageOverrideDefaults",
            "marginsMm",
            "layoutMode",
            "outputMode",
            "lastUsedAtMs",
            LEGACY_DETECTION,
        ];
        let mut bad = entry["lastUsedAtMs"].as_f64().is_none_or(|v| v < 0.0)
            || entry
                .as_object()
                .is_some_and(|map| map.keys().any(|key| !fields.contains(&key.as_str())));
        if let Some(value) = entry.get("marginsMm") {
            options.margins_mm = margins(value, Margins::default());
            good |= value.is_object();
            bad |= serde_json::from_value::<Margins>(value.clone()).is_err()
                || omitted(value, &json!(options.margins_mm));
        }
        if let Some(value) = entry.get("layoutMode") {
            let mode = serde_json::from_value(value.clone()).ok();
            good |= mode.is_some();
            bad |= mode.is_none();
            options.layout_mode = mode.unwrap_or(LayoutMode::Auto);
        }
        if let Some(value) = entry.get("outputMode") {
            let mode = serde_json::from_value(value.clone()).ok();
            good |= mode.is_some();
            bad |= mode.is_none();
            options.output_mode = mode
                .filter(|m| *m != OutputMode::Mixed)
                .unwrap_or(OutputMode::Auto);
        }
        let mut page = |value: &Value| {
            let decoded = stored_page(value);
            good |= decoded.is_some();
            bad |= decoded.as_ref().is_none_or(|v| omitted(value, &json!(v)));
            decoded
        };
        if let Some(mut defaults) = entry.get("pageOverrideDefaults").and_then(&mut page) {
            if defaults.margins_mm == Some(options.margins_mm) {
                defaults.margins_mm = None;
            }
            options.page_override_defaults = defaults;
        }
        let mut invalid_key = false;
        if let Some(pages) = entry.get("overrides") {
            if let Some(pages) = pages.as_object().filter(|p| p.len() <= DOCUMENT_MAX_PAGES) {
                for (key, value) in pages {
                    if let Ok(n) = key.parse::<u32>()
                        && n > 0
                        && n.to_string() == *key
                    {
                        if let Some(choice) = page(value) {
                            options.set_page(n, choice);
                        }
                    } else {
                        invalid_key = true;
                    }
                }
            } else {
                invalid_key = true;
            }
        }
        bad |= invalid_key;
        Choices {
            options: (good || !bad).then_some(options),
            unreadable: bad,
        }
    }
}

fn save_checked(profile: &Path, saved: &Saved) -> Result<(), fsio::AtomicWriteError> {
    let mut saved = saved.clone();
    saved.clean_legacy_detections();
    let documents = saved.other_blocks.get(DOCUMENTS);
    if !documents.is_some_and(|block| block.get().starts_with('{')) {
        let empty = RawValue::from_string("{}".to_owned())
            .map_err(|error| fsio::AtomicWriteError::BeforeReplace(error.into()))?;
        saved.other_blocks.insert(DOCUMENTS.to_owned(), empty);
    }
    let file = File {
        schema_version: SCHEMA,
        settings: Settings {
            known: preferences_value(&saved.preferences),
            other: &saved.other_settings,
        },
        other: &saved.other_blocks,
    };
    publish(profile, saved.pending_order, &file)
}

/// Under WRITE, publish the legacy settings first so a failed import can retry.
pub(crate) fn publish(
    profile: &Path,
    order: Option<ReadingOrder>,
    settings: &impl Serialize,
) -> Result<(), fsio::AtomicWriteError> {
    let mut bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| fsio::AtomicWriteError::BeforeReplace(error.into()))?;
    bytes.push(b'\n');
    fsio::write_atomic_checked(&path(profile), &bytes)?;
    if let Some(choice) = order {
        write_order(profile, choice)?;
    }
    Ok(())
}

fn write_order(profile: &Path, choice: ReadingOrder) -> Result<(), fsio::AtomicWriteError> {
    let record = json!(OrderRecord {
        choice,
        legacy_rtl: choice == ReadingOrder::Rtl
    });
    fsio::write_atomic_checked(&profile.join(ORDER_FILE), record.to_string().as_bytes())
}

/// Only an explicit edit may replace a damaged record. Keep its bytes first.
fn prepare_order(profile: &Path, previous: ReadingOrder) -> std::io::Result<()> {
    use std::io::{ErrorKind, Write};
    let Some(bytes) = order_bytes(profile)? else {
        // A cut after projecting LTR must not turn an established legacy RTL into Auto.
        if previous == ReadingOrder::Rtl {
            write_order(profile, previous).map_err(fsio::AtomicWriteError::into_io)?;
        }
        return Ok(());
    };
    if serde_json::from_slice::<OrderRecord>(&bytes).is_ok() {
        return Ok(());
    }
    let _write = gate::write()?;
    for index in 0..8 {
        let copy = profile.join(format!("{ORDER_FILE}.corrupt.{index}"));
        match std::fs::File::create_new(&copy) {
            Ok(mut file) => {
                let written = file.write_all(&bytes).and_then(|()| fsio::sync_file(&file));
                drop(file);
                if let Err(error) = written {
                    let _ = std::fs::remove_file(copy);
                    return Err(error);
                }
                return fsio::sync_dir(profile);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if std::fs::symlink_metadata(&copy)?.is_file()
                    && std::fs::read(&copy).is_ok_and(|kept| kept == bytes)
                {
                    return fsio::sync_dir(profile);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

fn save_patch(profile: &Path, mut saved: Saved, patch: &GeneralPatch) -> std::io::Result<()> {
    if patch.reading_order.is_some() {
        prepare_order(profile, saved.preferences.reading_order)?;
    }
    patch.apply(&mut saved);
    save(profile, &saved)
}

/// Saves the settings and any new direction choice.
pub fn save(profile: &Path, saved: &Saved) -> std::io::Result<()> {
    save_checked(profile, saved).map_err(fsio::AtomicWriteError::into_io)
}

/// Reads, records and writes `options`' general preferences in one step.
#[cfg(test)]
pub fn update(profile: &Path, options: &Options, now_ms: f64) -> std::io::Result<()> {
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    let saved = load_locked(profile, now_ms)?;
    let patch = GeneralPatch::diff(&saved.preferences, options);
    save_patch(profile, saved, &patch)
}

/// One write at a time for choices, and one for the separate detection cache file.
pub(crate) static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static DETECTION_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetectionEntry {
    data: String,
    last_used_at_ms: f64,
}

/// Reads the separate detection cache file without ever quarantining, notifying, or writing.
fn read_detections(profile: &Path) -> BTreeMap<String, DetectionEntry> {
    let Ok(file) = std::fs::File::open(detections_path(profile)) else {
        return BTreeMap::new();
    };
    let mut bytes = Vec::new();
    if file
        .metadata()
        .ok()
        .is_none_or(|meta| !meta.is_file() || meta.len() > MAX_DETECTIONS_BYTES)
        || file
            .take(MAX_DETECTIONS_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        || bytes.len() as u64 > MAX_DETECTIONS_BYTES
    {
        return BTreeMap::new();
    }
    let mut entries: BTreeMap<String, DetectionEntry> =
        serde_json::from_slice(&bytes).unwrap_or_default();
    entries.retain(|_, entry| entry.last_used_at_ms.is_finite());
    entries
}

pub(super) fn detection(profile: &Path, sha256: &str) -> Option<String> {
    read_detections(profile)
        .into_iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(sha256))
        .map(|(_, entry)| entry.data)
}

/// Stores the analysis in its own disposable file so choices and cache never share a file,
/// entry, size budget, or eviction. Only the last few analyses survive.
pub(super) fn keep_detection(profile: &Path, sha256: &str, data: String) -> Option<()> {
    let _held = DETECTION_WRITE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut entries = read_detections(profile);
    entries.retain(|key, _| !key.eq_ignore_ascii_case(sha256));
    let last_used_at_ms = entries.values().fold(now_ms(), |used, other| {
        used.max(other.last_used_at_ms + 1.0)
    });
    while entries.len() >= MAX_DETECTIONS {
        let oldest = entries
            .iter()
            .min_by(|a, b| a.1.last_used_at_ms.total_cmp(&b.1.last_used_at_ms))?
            .0
            .clone();
        entries.remove(&oldest);
    }
    entries.insert(
        sha256.to_ascii_lowercase(),
        DetectionEntry {
            data,
            last_used_at_ms,
        },
    );
    let mut bytes = serde_json::to_vec(&entries).ok()?;
    bytes.push(b'\n');
    (bytes.len() as u64 <= MAX_DETECTIONS_BYTES)
        .then(|| fsio::write_atomic(&detections_path(profile), &bytes).ok())?
}

/// Reads the current profile file, overlays only the changed fields in `patch`, and saves.
pub fn update_patch(profile: &Path, patch: &GeneralPatch, now_ms: f64) -> std::io::Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let _held = WRITE.lock().unwrap_or_else(|poison| poison.into_inner());
    save_patch(profile, load_locked(profile, now_ms)?, patch)
}

/// The worker reads the prior entry under the same lock as the write. A pending
/// first load needs that entry even when it finishes after the write.
#[derive(Debug, PartialEq)]
pub struct DocumentStored {
    pub file: FileId,
    pub sha256: String,
    pub previous: Option<Options>,
    pub unreadable: bool,
}

/// Prepared choices and reconciliation inputs built under `WRITE` once the actual on-disk entry
/// for the document has been read.
pub struct PreparedDocumentWrite {
    pub options: Options,
    pub base: Option<Options>,
    pub uncertain: Vec<Options>,
}

/// Outcome of `write_document_with`, distinguishing a failure before replacing the settings file
/// from a directory-flush failure after replacement.
pub enum DocumentWriteOutcome {
    Stored(DocumentStored),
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
    prepare: impl FnOnce(Option<&Options>, bool) -> (PreparedDocumentWrite, T),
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
    let entries = saved.matching(&sha256);
    let Choices {
        options: previous,
        unreadable,
    } = saved.preferred(&entries);
    let (prepared, context) = prepare(previous.as_ref(), unreadable);
    let options = match (&prepared.base, &previous) {
        (Some(base), Some(stored)) => {
            merge_edits_with_uncertain(base, &prepared.uncertain, stored, &prepared.options)
        }
        _ => prepared.options,
    };
    // A later read would refuse the whole entry, so the one before stays.
    if options.page_overrides.len() > DOCUMENT_MAX_PAGES {
        let outcome = DocumentWriteOutcome::Refused(NotStored::TooManyPages);
        settle(context, &outcome);
        return outcome;
    }
    if !saved.record_document(&sha256, &options, now_ms) {
        let outcome = DocumentWriteOutcome::Refused(NotStored::NoRoom);
        settle(context, &outcome);
        return outcome;
    }
    if (unreadable || entries.len() > 1)
        && entries
            .iter()
            .any(|raw| archive(profile, &sha256, raw).is_err())
    {
        let outcome = DocumentWriteOutcome::Refused(NotStored::ArchiveFailed);
        settle(context, &outcome);
        return outcome;
    }
    let outcome = match save_checked(profile, &saved) {
        Ok(()) => DocumentWriteOutcome::Stored(DocumentStored {
            file,
            sha256,
            previous,
            unreadable,
        }),
        Err(fsio::AtomicWriteError::AfterReplace(error)) => {
            DocumentWriteOutcome::Uncertain { previous, error }
        }
        Err(fsio::AtomicWriteError::BeforeReplace(error)) => DocumentWriteOutcome::Failed(error),
    };
    settle(context, &outcome);
    outcome
}

/// Puts the changes of `document` on its stored entry and returns its file and SHA-256, or why nothing was
/// written. Hashes the file, so never on the UI thread. The caller keeps the writes of one file in
/// order.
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
            (
                PreparedDocumentWrite {
                    options: document.options.clone(),
                    base: document.base.clone(),
                    uncertain: Vec::new(),
                },
                (),
            )
        },
        |(), _| {},
    ) {
        DocumentWriteOutcome::Stored(saved) => Ok(Ok(saved)),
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
pub(crate) fn choose_order(dir: &Path, order: ReadingOrder) {
    let patch = GeneralPatch {
        reading_order: Some(order),
        ..Default::default()
    };
    update_patch(dir, &patch, 1.).unwrap();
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
    fn interrupted_order_changes_cover_both_writes() {
        use ReadingOrder::{Auto, Ltr, Rtl};
        for &before in ReadingOrder::ALL {
            for &after in ReadingOrder::ALL {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                choose_order(root, before);
                let file = root.join(ORDER_FILE);
                let old = std::fs::read(&file).unwrap();
                choose_order(root, after);
                let read = || load(root, 2.).unwrap().preferences.reading_order;
                assert_eq!(read(), after);
                std::fs::write(file, old).unwrap();
                let cut = match (before, after) {
                    (_, Rtl) => Rtl,
                    (Rtl, Auto | Ltr) => Ltr,
                    _ => before,
                };
                assert_eq!(read(), cut, "{before:?} to {after:?}");
            }
        }
    }

    #[test]
    fn first_change_from_legacy_rtl_survives_a_cut_before_the_final_record() {
        use crate::store::drill::testing as hooks;
        use ReadingOrder::{Ltr, Rtl};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let settings = path(root);
        std::fs::write(
            &settings,
            r#"{"schemaVersion":2,"settings":{"readingOrder":"rtl"}}"#,
        )
        .unwrap();
        let mut edit = load(root, 1.).unwrap().preferences;
        assert_eq!(edit.reading_order, Rtl);
        edit.reading_order = Ltr;
        hooks::on("manifest-temp-written", move || {
            if std::fs::read_to_string(&settings)?.contains("ltr") {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            Ok(())
        });
        let result = update(root, &edit, 2.);
        hooks::clear();
        assert!(result.is_err());
        assert_eq!(load(root, 3.).unwrap().preferences.reading_order, Ltr);
    }

    #[test]
    fn damaged_order_does_not_block_other_choices() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join(ORDER_FILE);
        for (index, damaged) in ["{", "{}", r#"{"choice":"unsupported"}"#]
            .iter()
            .enumerate()
        {
            choose_order(root, ReadingOrder::Rtl);
            std::fs::write(&file, damaged).unwrap();
            let mut edit = load(root, 1.).unwrap().preferences;
            assert_eq!(edit.reading_order, ReadingOrder::Rtl);
            edit.crop = !edit.crop;
            update(root, &edit, 2.).unwrap();
            assert_eq!(load(root, 3.).unwrap().preferences, edit);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), *damaged);
            edit.reading_order = ReadingOrder::Auto;
            update(root, &edit, 4.).unwrap();
            assert_eq!(load(root, 5.).unwrap().preferences, edit);
            let copy = root.join(format!("{ORDER_FILE}.corrupt.{index}"));
            assert_eq!(std::fs::read_to_string(copy).unwrap(), *damaged);
        }
        assert_eq!(
            std::fs::read_to_string(root.join(format!("{ORDER_FILE}.corrupt.0"))).unwrap(),
            "{"
        );
    }

    #[test]
    fn repeated_full_disk_retries_keep_one_damaged_order_copy() {
        use crate::store::drill::testing as hooks;
        use ReadingOrder::{Auto, Rtl};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        choose_order(root, Rtl);
        let file = root.join(ORDER_FILE);
        std::fs::write(&file, b"{").unwrap();
        let mut edit = load(root, 1.).unwrap().preferences;
        edit.reading_order = Auto;
        hooks::on("manifest-temp-written", || {
            Err(std::io::ErrorKind::StorageFull.into())
        });
        for _ in 0..9 {
            let error = update(root, &edit, 2.).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
            assert_eq!(std::fs::read(&file).unwrap(), b"{");
        }
        hooks::clear();
        update(root, &edit, 3.).unwrap();
        assert_eq!(load(root, 4.).unwrap().preferences.reading_order, Auto);
        let copies: Vec<_> = std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{ORDER_FILE}.corrupt."))
            })
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).unwrap(), b"{");
    }

    #[test]
    fn legacy_writer_and_a_second_window_preserve_direction() {
        use ReadingOrder::{Auto, Ltr, Rtl};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |order| {
            let file =
                json!({"schemaVersion":2,"settings":{"readingOrder":order},"documentOverrides":{}});
            std::fs::write(path(root), file.to_string()).unwrap();
            load(root, 2.).unwrap().preferences.reading_order
        };
        assert_eq!(write(Ltr), Auto);
        assert_eq!(write(Rtl), Rtl);
        for &order in ReadingOrder::ALL {
            choose_order(root, order);
            assert_eq!(write(Rtl), Rtl);
            assert_eq!(write(Ltr), if order == Auto { Auto } else { Ltr });
        }
        let old = load(root, 3.).unwrap().preferences;
        let mut edit = old.clone();
        edit.crop = !edit.crop;
        choose_order(root, Rtl);
        update_patch(root, &GeneralPatch::diff(&old, &edit), 4.).unwrap();
        let loaded = load(root, 5.).unwrap().preferences;
        assert_eq!(loaded.reading_order, Rtl);
        assert_eq!(loaded.crop, edit.crop);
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
        assert!(saved.record_document("old", &choices, 1.0));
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
            None,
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
    fn released_writers_leave_readable_choices() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/scan-settings.json")).unwrap();
        for case in cases {
            let settings = &case["settings"];
            let mut entry = json!({"lastUsedAtMs":1,"overrides":settings["pageOverrides"],
                "marginsMm":settings["marginsMm"],"layoutMode":settings["layoutMode"],
                "outputMode":settings["outputMode"]});
            for page in entry["overrides"].as_object_mut().unwrap().values_mut() {
                page["manualZones"] = json!({"picture":[],"fill":[]});
                page["manualSkewDegrees"] = Value::Null;
                page["placementOverrides"] = json!({});
            }
            let mut saved = saved_with(entry);
            let read = saved.read_choices(BOOK);
            assert!(!read.unreadable, "{case}");
            assert!(saved.record_document(BOOK, &read.options.unwrap(), 2.0));
            assert!(!saved.read_choices(BOOK).unreadable);
        }
    }

    #[test]
    fn unreadable_choices_do_not_bury_good_pages() {
        let page = json!(PageOverride {
            excluded: true,
            ..Default::default()
        });
        for time in [json!(1), json!("broken")] {
            let saved = saved_with(json!({"lastUsedAtMs": time, "overrides":
                {"1": page, "2": false, "3": page}}));
            let options = saved.document_options(BOOK).unwrap();
            assert!(options.page(1).excluded && options.page(3).excluded);
            assert!(!options.page(2).excluded);
        }
    }

    #[test]
    fn unreadable_choices_survive_the_fifty_first_book() {
        let mut saved = saved_with(json!({"lastUsedAtMs": 0, "overrides": {"1": false}}));
        let options = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        for i in 1..=MAX_DOCUMENTS {
            assert!(saved.record_document(&format!("{i:064x}"), &options, i as f64));
        }
        assert!(saved.document_entry(BOOK).is_some());
        assert!(saved.document_entry(&format!("{:064x}", 1)).is_none());
    }

    fn replace_damaged(dir: &Path, raw: &str) -> bool {
        let file = dir.join("book.pdf");
        std::fs::write(&file, b"book").unwrap();
        let hash = crate::preview_cache::hash_file(&file).unwrap();
        std::fs::write(
            path(dir),
            format!(
                r#"{{"schemaVersion":2,"settings":{{}},"documentOverrides":{{"{hash}":{raw}}}}}"#
            ),
        )
        .unwrap();
        let document = DocumentWrite {
            file: FileId::of(&file).unwrap(),
            path: file,
            sha256: None,
            content: None,
            options: Options {
                layout_mode: LayoutMode::ForceSingle,
                ..Default::default()
            },
            base: None,
        };
        let before = std::fs::read(path(dir)).unwrap();
        let result = write_document(dir, &document, 1.0).unwrap();
        if let Ok(written) = result {
            if let Some(previous) = written.previous {
                assert_eq!(previous.layout_mode, LayoutMode::ForceSingle);
            }
            let archive = dir.join("scan-choices-archive");
            let count = || std::fs::read_dir(&archive).unwrap().count();
            let archived = count();
            write_document(dir, &document, 2.0).unwrap().unwrap();
            assert_eq!(count(), archived);
            true
        } else {
            assert_eq!(std::fs::read(path(dir)).unwrap(), before);
            false
        }
    }

    #[test]
    fn case_variants_keep_the_best_choices_and_archive_both() {
        let dir = tempfile::tempdir().unwrap();
        let hash = crate::preview_cache::hash_reader(&b"book"[..]).unwrap();
        let upper = hash.to_uppercase();
        let newer = r#"{"lastUsedAtMs":2,"layoutMode":"force-single"}"#;
        let older = r#"{"lastUsedAtMs":1,"outputMode":"grayscale"}"#;
        let raw = format!(r#"{newer},"{upper}":{older}"#);
        assert!(replace_damaged(dir.path(), &raw));
        let archive = dir.path().join("scan-choices-archive");
        assert_eq!(std::fs::read_dir(archive).unwrap().count(), 2);
    }

    #[test]
    fn unreadable_choices_stay_in_place_when_archiving_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("scan-choices-archive"), b"blocked").unwrap();
        assert!(!replace_damaged(dir.path(), "false"));
    }

    #[test]
    fn unreadable_choices_archives_are_exclusive_and_never_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("scan-choices-archive");
        let mut originals = vec![
            "false".to_owned(),
            r#"{"lastUsedAtMs": 1, "layoutMode":"future"}"#.into(),
        ];
        for i in 0..19 {
            originals.push(format!(r#"{{"lastUsedAtMs":1,"future":  {i}}}"#));
        }
        for raw in &originals {
            assert!(replace_damaged(dir.path(), raw));
        }
        assert!(replace_damaged(dir.path(), "false"));
        let files: Vec<_> = std::fs::read_dir(archive)
            .unwrap()
            .map(|f| f.unwrap().path())
            .collect();
        assert_eq!(files.len(), originals.len());
        for file in files {
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(originals.contains(&raw));
            if raw == "false" {
                std::fs::write(&file, "different").unwrap();
                assert!(!replace_damaged(dir.path(), &raw));
                assert_eq!(std::fs::read_to_string(file).unwrap(), "different");
            }
        }
    }

    #[test]
    fn damaged_pages_are_not_used() {
        let page = |changed: Value| {
            let mut page = json!({"rotationDegrees": 0, "layoutOverride": "auto",
                "excluded": true, "manualSplit": null});
            for (key, value) in changed.as_object().unwrap() {
                page[key] = value.clone();
            }
            page
        };
        let good = page(json!({}));
        let used = |entry: Value| saved_with(entry).document_options(BOOK).is_some();
        assert!(used(json!({"lastUsedAtMs": 5, "overrides": {"1": good}})));
        for bad in [
            json!("text"),
            json!({"lastUsedAtMs": 5, "overrides": []}),
            json!({"lastUsedAtMs": 5, "overrides": {"0": good}}),
        ] {
            assert!(!used(bad.clone()), "{bad}");
        }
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
            let read = saved_with(entry).read_choices(BOOK);
            assert!(read.unreadable);
            let options = read.options.unwrap();
            assert!(options.page(1).excluded && !options.page(2).excluded);
        }
        assert!(!Saved::default().has_documents());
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
        assert_eq!(
            write_document(&dir, &document, 10.0).unwrap(),
            Ok(DocumentStored {
                file: document.file.clone(),
                sha256: sha256.clone(),
                previous: None,
                unreadable: false,
            })
        );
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
        saved.record_document(BOOK, &options, now);
        assert_eq!(read(&saved), Some(good));

        // As many pages as a read accepts.
        let mut most = Options::default();
        for page in 1..=DOCUMENT_MAX_PAGES as u32 {
            most.edit_page(page, |page| page.excluded = true);
        }
        assert!(saved.record_document(BOOK, &most, now));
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
        assert!(saved.record_document(&book(0), &options, normal));
        assert!(saved.record_document(&book(1), &options, normal + 200.0 * DAY_MS));
        assert!(has(&saved, 0), "a clock 200 days ahead");
        assert!(saved.record_document(&book(0), &options, normal + 1.0));
        assert!(has(&saved, 0) && has(&saved, 1), "the clock put right");

        // Room is made in the order of use, whatever the clock said: book 1 is now the oldest, and
        // book 2, written while the clock stood at 1970, is not.
        for i in 2..MAX_DOCUMENTS {
            let clock = if i == 2 { 0.0 } else { normal + i as f64 };
            assert!(saved.record_document(&book(i), &options, clock));
        }
        for (next, oldest) in [(MAX_DOCUMENTS, 1), (MAX_DOCUMENTS + 1, 0)] {
            assert!(has(&saved, oldest) && has(&saved, 2));
            assert!(saved.record_document(&book(next), &options, normal + next as f64));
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
        let mut saved = decode(
            br#"{"schemaVersion": 2, "settings": {}, "documentOverrides": {"odd": 1}}"#,
            None,
        )
        .unwrap();
        for i in 0..60u32 {
            saved.record_document(&format!("{i:064x}"), &options, f64::from(i));
        }
        assert_eq!(count(&saved), MAX_DOCUMENTS);
        assert!(saved.document_options(&format!("{:064x}", 10)).is_none());
        assert!(saved.document_options(&format!("{:064x}", 11)).is_some());
        assert!(saved.other_blocks[DOCUMENTS].get().contains("odd"));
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
        assert!(!saved.read_choices(BOOK).unreadable);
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
        assert!(!saved_with(entry.clone()).read_choices(BOOK).unreadable);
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

    #[test]
    fn detections_do_not_evict_choices_under_020_eviction_rule() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let choices = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        let hash = |n: usize| format!("{n:064x}");
        let mut saved = Saved::default();
        for i in 1..=47 {
            assert!(saved.record_document(&hash(i), &choices, i as f64));
        }
        save(profile, &saved).unwrap();
        for i in 101..=103 {
            keep_detection(profile, &hash(i), format!("det-{i}")).unwrap();
        }
        assert!(detections_path(profile).exists());

        // Apply the exact eviction rule of tag v0.2.0 (desktop/src/scan/preferences.rs:724-734)
        // when adding a 48th real choice to the on-disk file.
        let mut file: Value =
            serde_json::from_slice(&std::fs::read(path(profile)).unwrap()).unwrap();
        assert!(file.get("pageDetections").is_none());
        let overrides = file["documentOverrides"].as_object_mut().unwrap();
        while overrides.len() >= MAX_DOCUMENTS {
            let oldest = overrides
                .iter()
                .filter_map(|(key, entry)| Some((key.clone(), entry["lastUsedAtMs"].as_f64()?)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap()
                .0;
            overrides.remove(&oldest);
        }
        overrides.insert(
            hash(48),
            json!({"layoutMode": "force-single", "lastUsedAtMs": 48.0}),
        );
        std::fs::write(path(profile), serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let reloaded = load(profile, now_ms()).unwrap();
        for i in 1..=48 {
            assert_eq!(
                reloaded.document_options(&hash(i)),
                Some(choices.clone()),
                "choice {i} must survive v0.2.0 eviction"
            );
        }
        for i in 101..=103 {
            assert_eq!(
                detection(profile, &hash(i)).as_deref(),
                Some(format!("det-{i}").as_str())
            );
        }
    }

    #[test]
    fn import_brings_real_choices_for_pdf_with_detection_and_ignores_detections() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let target = dir.path().join("target");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let hash = |n: usize| format!("{n:064x}");
        let ours_choice = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        let theirs_choice = Options {
            layout_mode: LayoutMode::ForceTwoPage,
            ..Default::default()
        };

        // Target has 47 real choices plus 3 detections, including one for hash(48).
        let mut target_saved = Saved::default();
        for i in 1..=47 {
            assert!(target_saved.record_document(&hash(i), &ours_choice, i as f64));
        }
        save(&target, &target_saved).unwrap();
        for i in [48, 201, 202] {
            keep_detection(&target, &hash(i), format!("target-det-{i}")).unwrap();
        }

        // Source has real choices for hash(48), hash(49), hash(50), plus its own detections.
        let mut from_saved = Saved::default();
        for i in 48..=50 {
            assert!(from_saved.record_document(&hash(i), &theirs_choice, (100 + i) as f64));
        }
        save(&from, &from_saved).unwrap();
        keep_detection(&from, &hash(301), "from-det-301".into()).unwrap();

        let merged = crate::stable_import::merge_profile(&from, &target).unwrap();
        assert!(merged.any && merged.refused.is_empty());

        let loaded = load(&target, now_ms()).unwrap();
        for i in 48..=50 {
            assert_eq!(
                loaded.document_options(&hash(i)),
                Some(theirs_choice.clone()),
                "source choice {i} must be imported"
            );
        }
        assert!(
            detection(&target, &hash(301)).is_none(),
            "source detection must not be taken over"
        );
        assert_eq!(
            detection(&target, &hash(48)).as_deref(),
            Some("target-det-48")
        );
    }

    #[test]
    fn nightly_file_is_cleaned_on_next_write_keeping_all_choices_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let cache_only = format!("{:064x}", 1u32);
        let mixed = format!("{:064x}", 2u32);
        let plain = format!("{:064x}", 3u32);
        let nightly = json!({
            "schemaVersion": 2,
            "settings": {"binarization": "wolf"},
            "documentOverrides": {
                cache_only.clone(): {"lastUsedAtMs": 100.0, "pageDetection": "drop-me"},
                mixed.clone(): {
                    "lastUsedAtMs": 200.0,
                    "layoutMode": "force-single",
                    "pageDetection": "strip-me",
                    "futureField": [1, "keep"]
                },
                plain.clone(): {"lastUsedAtMs": 300.0, "outputMode": "grayscale"}
            }
        });
        let before_bytes = serde_json::to_vec_pretty(&nightly).unwrap();
        std::fs::write(path(profile), &before_bytes).unwrap();

        // A read must never write, and must not treat the cache-only entry as user choices.
        let read = load(profile, 500.0).unwrap();
        assert_eq!(read.preferences.binarization, Binarization::Wolf);
        assert!(read.document_options(&cache_only).is_none());
        assert_eq!(
            read.document_options(&mixed).unwrap().layout_mode,
            LayoutMode::ForceSingle
        );
        assert_eq!(
            read.document_options(&plain).unwrap().output_mode,
            OutputMode::Grayscale
        );
        assert_eq!(std::fs::read(path(profile)).unwrap(), before_bytes);

        // Next write cleans legacy `pageDetection` out of `documentOverrides`.
        let patch = GeneralPatch {
            crop: Some(false),
            ..Default::default()
        };
        update_patch(profile, &patch, 600.0).unwrap();
        let after: Value = serde_json::from_slice(&std::fs::read(path(profile)).unwrap()).unwrap();
        let overrides = after["documentOverrides"].as_object().unwrap();
        assert!(
            !overrides.contains_key(&cache_only),
            "cache-only Nightly entry must disappear"
        );
        assert!(
            overrides[&mixed].get("pageDetection").is_none(),
            "pageDetection must be removed from mixed entry"
        );
        assert_eq!(overrides[&mixed]["layoutMode"], "force-single");
        assert_eq!(overrides[&mixed]["futureField"], json!([1, "keep"]));
        assert_eq!(overrides[&plain]["outputMode"], "grayscale");
    }

    #[test]
    fn resetting_choices_keeps_valid_detection() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let file = dir.path().join("book.pdf");
        std::fs::write(&file, b"sample-pdf-bytes").unwrap();
        let sha256 = crate::preview_cache::hash_file(&file).unwrap();
        let other = format!("{:064x}", 99u32);

        let choices = Options {
            layout_mode: LayoutMode::ForceSingle,
            ..Default::default()
        };
        let mut doc = DocumentWrite {
            file: FileId::of(&file).unwrap(),
            path: file.clone(),
            sha256: Some(sha256.clone()),
            content: None,
            options: choices.clone(),
            base: Some(Options::default()),
        };
        write_document(profile, &doc, 10.0).unwrap().unwrap();
        keep_detection(profile, &sha256, "this-det".into()).unwrap();
        keep_detection(profile, &other, "other-det".into()).unwrap();
        assert_eq!(detection(profile, &sha256).as_deref(), Some("this-det"));

        // Resetting back to defaults removes the choices entry but leaves the separate detection
        // cache intact; the detector's own signatures and content hash decide reuse.
        doc.base = Some(choices);
        doc.options = Options::default();
        write_document(profile, &doc, 20.0).unwrap().unwrap();
        let text = std::fs::read_to_string(path(profile)).unwrap();
        assert!(
            !text.contains(&sha256),
            "reset choices must leave no documentOverrides entry"
        );
        assert_eq!(detection(profile, &sha256).as_deref(), Some("this-det"));
        assert_eq!(detection(profile, &other).as_deref(), Some("other-det"));
    }

    #[test]
    fn damaged_choices_block_stays_byte_for_byte_after_detection() {
        for damaged in [
            br#"{"schemaVersion":2,"settings":{"binarization":"wolf"},"documentOverrides":[1,2,3]}"#
                .as_slice(),
            br#"{"schemaVersion":2,"settings":{},"documentOverrides":"corrupt"}"#.as_slice(),
            br#"{"schemaVersion":2,"settings":{},"documentOverrides":null}"#.as_slice(),
            b"{ torn json",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path();
            std::fs::write(path(profile), damaged).unwrap();

            assert!(detection(profile, BOOK).is_none());
            keep_detection(profile, BOOK, "cached".into()).unwrap();
            assert_eq!(detection(profile, BOOK).as_deref(), Some("cached"));
            assert_eq!(
                std::fs::read(path(profile)).unwrap(),
                damaged,
                "detection writes must never touch scan-cleanup-settings.json"
            );
            assert!(!take_reset(profile));
            let entries: Vec<_> = std::fs::read_dir(profile)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !entries.iter().any(|name| name.contains(".corrupt")),
                "unexpected quarantine files: {entries:?}"
            );
        }
    }

    #[test]
    fn damaged_or_oversized_detection_file_is_ignored_and_replaced_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let choices = json!({
            "schemaVersion": 2,
            "settings": {"binarization": "wolf"},
            "documentOverrides": {
                BOOK: {"lastUsedAtMs": 5.0, "layoutMode": "force-single"}
            }
        });
        let choices_before = serde_json::to_vec_pretty(&choices).unwrap();
        std::fs::write(path(profile), &choices_before).unwrap();

        let oversized = vec![b' '; (MAX_DETECTIONS_BYTES + 16) as usize];
        let bad_entry = serde_json::to_vec(&json!({BOOK: 123, "bad": {"data": 42}})).unwrap();
        for damaged in [
            b"{ torn".as_slice(),
            br#""corrupt""#,
            b"[1, 2, 3]",
            b"null",
            bad_entry.as_slice(),
            oversized.as_slice(),
        ] {
            std::fs::write(detections_path(profile), damaged).unwrap();

            // Read treats damaged/oversized file as empty, never writes, notifies, or quarantines.
            assert!(detection(profile, BOOK).is_none());
            assert_eq!(std::fs::read(detections_path(profile)).unwrap(), damaged);
            assert_eq!(std::fs::read(path(profile)).unwrap(), choices_before);
            assert!(!take_reset(profile));
            let entries: Vec<_> = std::fs::read_dir(profile)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !entries.iter().any(|name| name.contains(".corrupt")),
                "damaged detection file must never be quarantined: {entries:?}"
            );

            // Choices load intact, and the next detection write replaces the damaged cache file
            // without touching scan-cleanup-settings.json.
            let loaded = load(profile, 10.0).unwrap();
            assert_eq!(loaded.preferences.binarization, Binarization::Wolf);
            assert_eq!(
                loaded.document_options(BOOK).unwrap().layout_mode,
                LayoutMode::ForceSingle
            );
            keep_detection(profile, BOOK, "fresh".into()).unwrap();
            assert_eq!(detection(profile, BOOK).as_deref(), Some("fresh"));
            assert_eq!(std::fs::read(path(profile)).unwrap(), choices_before);
        }
    }

    #[test]
    fn near_four_mib_choices_file_imports_with_detections_present() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let target = dir.path().join("target");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let hash = |n: usize| format!("{n:064x}");

        // Build a valid scan-cleanup-settings.json in `from` just under the 4 MiB import cap
        // (~3.85 MiB), while detections (~1.5 MiB) would have pushed a shared file well over 4 MiB.
        let mut overrides = serde_json::Map::new();
        let pad = "p".repeat(120 * 1024);
        for i in 1..=32 {
            overrides.insert(
                hash(i),
                json!({
                    "lastUsedAtMs": i as f64,
                    "layoutMode": "force-single",
                    "unknownPayload": pad,
                }),
            );
        }
        let choices_bytes = serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "settings": {"binarization": "wolf"},
            "documentOverrides": overrides,
        }))
        .unwrap();
        assert!(
            choices_bytes.len() > 3_800_000 && choices_bytes.len() < (4 << 20),
            "expected choices file just under 4 MiB, got {} bytes",
            choices_bytes.len()
        );
        std::fs::write(path(&from), &choices_bytes).unwrap();

        let big_detection = "d".repeat(500 * 1024);
        for i in 101..=103 {
            keep_detection(&from, &hash(i), big_detection.clone()).unwrap();
            keep_detection(&target, &hash(i), big_detection.clone()).unwrap();
        }
        let det_len = std::fs::metadata(detections_path(&from)).unwrap().len();
        assert!(choices_bytes.len() as u64 + det_len > (4 << 20));

        let merged = crate::stable_import::merge_profile(&from, &target).unwrap();
        assert!(merged.any && merged.refused.is_empty());
        let loaded = load(&target, now_ms()).unwrap();
        assert_eq!(loaded.preferences.binarization, Binarization::Wolf);
        assert_eq!(
            loaded.document_options(&hash(1)).unwrap().layout_mode,
            LayoutMode::ForceSingle
        );
        assert_eq!(
            loaded.document_options(&hash(32)).unwrap().layout_mode,
            LayoutMode::ForceSingle
        );
    }
}
