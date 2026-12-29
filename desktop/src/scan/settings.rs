//! What a scan cleanup is asked to do (section 11.2), as Electron's renderer sends it to the engine:
//! `IScanCleanupOptions` with its document-wide values and per-page overrides
//! (`scanCleanupSettings.ts`, `scanCleanupPageOverrides.ts`, `ipcRequestCodecs.ts`). The engine owns
//! every policy that turns these into pixels; this module only holds the reader's choices and writes
//! them as the engine's `settings` value, field for field.
//!
//! The two signatures say which choices detection and placement calibration were measured under, after
//! `createScanCleanupDetectionSignature.ts`. A manual crop is not part of the detection signature: it is
//! an override the engine applies over the measured box, so a later detection can never replace it.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Maximum scan-cleanup margin in millimetres (`native/scan-job` converts mm directly).
pub const MARGIN_MAX_MM: f64 = 100.0;
/// `SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES` / `MAX_DEGREES`.
pub const MANUAL_SKEW_MIN_DEGREES: f64 = -15.0;
pub const MANUAL_SKEW_MAX_DEGREES: f64 = 15.0;
/// `SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN` / `MAX`.
pub const AUTO_DEWARP_DEPTH_MIN: f64 = 0.5;
pub const AUTO_DEWARP_DEPTH_MAX: f64 = 4.0;
/// `SCAN_CLEANUP_PAGE_PLAN_RECIPE_EPOCH` and `SCAN_CLEANUP_PRINT_FRAME_EPOCH`.
const PAGE_PLAN_EPOCH: u32 = 3;
const PRINT_FRAME_EPOCH: u32 = 2;

#[cfg(test)]
thread_local! {
    static DETECTION_SIGNATURE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn detection_signature_calls() -> usize {
    DETECTION_SIGNATURE_CALLS.with(std::cell::Cell::get)
}

macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $id:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            #[default]
            $(#[serde(rename = $id)] $variant),+
        }

        impl $name {
            #[allow(dead_code)]
            pub const ALL: &[Self] = &[$(Self::$variant),+];
        }
    };
}

choice!(
    /// `SCAN_CLEANUP_OUTPUT_MODE_SETTINGS`.
    OutputMode { Auto = "auto", Bw = "bw", Mixed = "mixed", Grayscale = "grayscale", Color = "color" }
);
choice!(
    /// `SCAN_CLEANUP_BINARIZATION_METHODS`. Auto is the paper/ink midpoint route; Wolf and Sauvola are
    /// explicit choices only (`what-scans-work.md`).
    Binarization { Auto = "auto", Otsu = "otsu", Sauvola = "sauvola", Wolf = "wolf" }
);
choice!(
    /// `SCAN_CLEANUP_LAYOUT_MODES`.
    LayoutMode { Auto = "auto", ForceSingle = "force-single", ForceTwoPage = "force-two-page" }
);
choice!(
    /// `SCAN_CLEANUP_DESPECKLE_LEVELS`; the default is the second variant below.
    Despeckle { Normal = "normal", Off = "off", Cautious = "cautious", Aggressive = "aggressive" }
);
choice!(
    /// `SCAN_CLEANUP_READING_ORDERS`.
    ReadingOrder { Auto = "auto", Ltr = "ltr", Rtl = "rtl" }
);
choice!(
    /// `SCAN_CLEANUP_ALIGNMENTS`. `ink` keeps each output's content where the source ink was.
    Alignment {
        Ink = "ink",
        TopLeft = "top-left",
        TopCenter = "top-center",
        TopRight = "top-right",
        CenterLeft = "center-left",
        Center = "center",
        CenterRight = "center-right",
        BottomLeft = "bottom-left",
        BottomCenter = "bottom-center",
        BottomRight = "bottom-right",
    }
);
choice!(
    /// `SCAN_CLEANUP_PAGE_LAYOUT_OVERRIDES`.
    PageLayout { Auto = "auto", Single = "single", Spread = "spread", KeepLeft = "keep-left", KeepRight = "keep-right" }
);

/// One output of a sheet: the whole page, or a half of a spread (`SCAN_CLEANUP_OUTPUT_HALVES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Half {
    Full,
    Left,
    Right,
}

impl Half {
    pub const ALL: [Self; 3] = [Self::Full, Self::Left, Self::Right];

    pub fn id(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "full" => Self::Full,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Margins {
    pub left_mm: f64,
    pub top_mm: f64,
    pub right_mm: f64,
    pub bottom_mm: f64,
}

impl Default for Margins {
    fn default() -> Self {
        Self::all(5.0)
    }
}

impl Margins {
    pub fn all(mm: f64) -> Self {
        Self {
            left_mm: mm,
            top_mm: mm,
            right_mm: mm,
            bottom_mm: mm,
        }
    }

    /// `clampScanCleanupMargin`.
    pub fn clamped(self) -> Self {
        let c = |v: f64| {
            if v.is_finite() {
                v.clamp(0.0, MARGIN_MAX_MM)
            } else {
                5.0
            }
        };
        Self {
            left_mm: c(self.left_mm),
            top_mm: c(self.top_mm),
            right_mm: c(self.right_mm),
            bottom_mm: c(self.bottom_mm),
        }
    }
}

/// A rectangle in normalized coordinates of the page as turned by `rotation_degrees`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub rotation_degrees: u16,
    pub x_normalized: f64,
    pub y_normalized: f64,
    pub width_normalized: f64,
    pub height_normalized: f64,
}

impl Rect {
    /// Kept inside the page with a visible size, as `normalizePreviewContentBox` clamps.
    pub fn clamped(self) -> Self {
        let x = self.x_normalized.clamp(0.0, 1.0);
        let y = self.y_normalized.clamp(0.0, 1.0);
        Self {
            rotation_degrees: self.rotation_degrees,
            x_normalized: x,
            y_normalized: y,
            width_normalized: self.width_normalized.clamp(0.0, 1.0 - x),
            height_normalized: self.height_normalized.clamp(0.0, 1.0 - y),
        }
    }
}

/// A manual cut of a spread (`manualSplit`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Split {
    pub x_normalized: f64,
    pub rotation_degrees: u16,
}

/// One vertex of a manual zone polygon (`NormalizedZonePoint`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZonePoint {
    pub x_normalized: f64,
    pub y_normalized: f64,
}

/// A normalized polygon drawn on the turned page (`NormalizedZonePolygon`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZonePolygon {
    pub points: Vec<ZonePoint>,
    pub rotation_degrees: u16,
}

impl ZonePolygon {
    pub fn rectangle(x: f64, y: f64, w: f64, h: f64, rotation_degrees: u16) -> Self {
        let x0 = x.clamp(0.0, 1.0);
        let y0 = y.clamp(0.0, 1.0);
        let x1 = (x + w).clamp(0.0, 1.0);
        let y1 = (y + h).clamp(0.0, 1.0);
        Self {
            points: vec![
                ZonePoint {
                    x_normalized: x0,
                    y_normalized: y0,
                },
                ZonePoint {
                    x_normalized: x1,
                    y_normalized: y0,
                },
                ZonePoint {
                    x_normalized: x1,
                    y_normalized: y1,
                },
                ZonePoint {
                    x_normalized: x0,
                    y_normalized: y1,
                },
            ],
            rotation_degrees: rotation_degrees % 360,
        }
    }

    /// Axis-aligned bounding box `(x, y, w, h)` in normalized coordinates.
    pub fn bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let first = self.points.first()?;
        let (mut min_x, mut max_x) = (first.x_normalized, first.x_normalized);
        let (mut min_y, mut max_y) = (first.y_normalized, first.y_normalized);
        for pt in &self.points[1..] {
            min_x = min_x.min(pt.x_normalized);
            max_x = max_x.max(pt.x_normalized);
            min_y = min_y.min(pt.y_normalized);
            max_y = max_y.max(pt.y_normalized);
        }
        Some((
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        ))
    }
}

choice!(
    /// ScanTailor's three-pass picture mask layer ordering (`PictureZoneLayer`).
    PictureZoneLayer {
        Painter2 = "painter2",
        Eraser1 = "eraser1",
        Eraser3 = "eraser3",
    }
);

/// A picture-preservation or eraser zone (`PictureZone`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PictureZone {
    pub polygon: ZonePolygon,
    pub layer: PictureZoneLayer,
}

/// Per-page manual picture and background-fill zones (`ManualZones`, PR-S08).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualZones {
    #[serde(default)]
    pub picture: Vec<PictureZone>,
    #[serde(default)]
    pub fill: Vec<ZonePolygon>,
}

impl ManualZones {
    pub fn is_empty(&self) -> bool {
        self.picture.is_empty() && self.fill.is_empty()
    }
}

/// Per-half values (`manualContentBoxes`, `placementOverrides`): absent halves are omitted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PerHalf<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<T>,
}

impl<T> PerHalf<T> {
    pub fn is_empty(&self) -> bool {
        self.full.is_none() && self.left.is_none() && self.right.is_none()
    }

    pub fn get(&self, half: Half) -> Option<&T> {
        match half {
            Half::Full => self.full.as_ref(),
            Half::Left => self.left.as_ref(),
            Half::Right => self.right.as_ref(),
        }
    }

    pub fn set(&mut self, half: Half, value: Option<T>) {
        *match half {
            Half::Full => &mut self.full,
            Half::Left => &mut self.left,
            Half::Right => &mut self.right,
        } = value;
    }
}

/// A turned half has coordinates relative to its own edge, measured in whole-sheet units.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Spread {
    pub(super) kept: PageLayout,
    pub(super) split: Option<Split>,
    pub(super) seam: Option<f64>,
    pub(super) boxes: [Option<Rect>; 2],
    pub(super) placement: [Option<Alignment>; 2],
}

impl Spread {
    fn flipped(&self, degrees: u16) -> Self {
        let seam = self.split.map(|s| s.x_normalized).or(self.seam);
        // A checkpoint from before measured seams cannot locate a half crop on the opposite turn.
        let boxes = seam
            .map(|x| {
                [
                    self.boxes[1].map(|r| r.turned(degrees, 1.0 - x)),
                    self.boxes[0].map(|r| r.turned(degrees, x)),
                ]
            })
            .unwrap_or_default();
        Self {
            kept: match self.kept {
                PageLayout::KeepLeft => PageLayout::KeepRight,
                PageLayout::KeepRight => PageLayout::KeepLeft,
                _ => PageLayout::Auto,
            },
            split: self.split.map(|split| Split {
                x_normalized: 1.0 - split.x_normalized,
                rotation_degrees: degrees,
            }),
            seam: self.seam.map(|x| 1.0 - x),
            boxes,
            placement: [self.placement[1], self.placement[0]],
        }
    }
}

/// Original coordinates avoid roundoff. Only parked spreads need separate checkpoint storage.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turns {
    full: Option<Rect>,
    zones: ManualZones,
    pub(super) spreads: [Spread; 4],
}

impl Rect {
    fn turned(mut self, degrees: u16, width: f64) -> Self {
        let turn = (degrees + 360 - self.rotation_degrees) % 360;
        if matches!(turn, 180 | 270) {
            self.x_normalized = (width - self.x_normalized - self.width_normalized).max(0.);
        }
        if matches!(turn, 90 | 180) {
            self.y_normalized = (1. - self.y_normalized - self.height_normalized).max(0.);
        }
        if matches!(turn, 90 | 270) {
            std::mem::swap(&mut self.x_normalized, &mut self.y_normalized);
            std::mem::swap(&mut self.width_normalized, &mut self.height_normalized);
        }
        self.rotation_degrees = degrees;
        self
    }
}

impl ManualZones {
    fn turned(&self, degrees: u16) -> Self {
        let mut zones = self.clone();
        let pictures = zones.picture.iter_mut().map(|z| &mut z.polygon);
        for poly in pictures.chain(&mut zones.fill) {
            let steps = (degrees + 360 - poly.rotation_degrees) % 360 / 90;
            for p in &mut poly.points {
                for _ in 0..steps {
                    (p.x_normalized, p.y_normalized) = (1.0 - p.y_normalized, p.x_normalized);
                }
            }
            poly.rotation_degrees = degrees;
        }
        zones
    }
}

/// One page's own choices (`IScanCleanupPageOverride` as `createScanCleanupPageOverride` normalizes it:
/// empty collections omitted).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageOverride {
    #[serde(skip)]
    pub turns: Option<Arc<Turns>>,
    #[serde(skip)]
    pub box_seam: Option<f64>,
    pub rotation_degrees: u16,
    pub layout_override: PageLayout,
    pub excluded: bool,
    pub manual_split: Option<Split>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_skew_degrees: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mode_override: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "PerHalf::is_empty")]
    pub manual_content_boxes: PerHalf<Rect>,
    #[serde(default, skip_serializing_if = "ManualZones::is_empty")]
    pub manual_zones: ManualZones,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margins_mm: Option<Margins>,
    #[serde(default, skip_serializing_if = "PerHalf::is_empty")]
    pub placement_overrides: PerHalf<Alignment>,
}

impl PageOverride {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn choose_layout(&mut self, layout: PageLayout) {
        self.layout_override = layout;
        if let Some(turns) = &mut self.turns {
            let turns = Arc::make_mut(turns);
            for spread in &mut turns.spreads {
                spread.kept = PageLayout::Auto;
            }
            if *turns == Turns::default() {
                self.turns = None;
            }
        }
    }

    /// Only the opposite angle has a crop to apply now. The other axis stays parked.
    pub(super) fn turned_crop(&self) -> Option<[Option<Rect>; 2]> {
        let source = &self.turns.as_ref()?.spreads[usize::from(self.rotation_degrees / 90) ^ 2];
        let boxes = &self.manual_content_boxes;
        let pending = source.split.is_none() && source.seam.is_none();
        (source.boxes.iter().any(Option::is_some)
            && (pending || boxes.left.is_some() || boxes.right.is_some()))
        .then_some(source.boxes)
    }

    pub(super) fn waiting_for_fold(&self) -> bool {
        let boxes = &self.manual_content_boxes;
        boxes.left.is_none() && boxes.right.is_none() && self.turned_crop().is_some()
    }

    pub(super) fn measured_fold(&mut self, seam: f64) {
        if self.waiting_for_fold()
            && let Some(turns) = &mut self.turns
        {
            let index = usize::from(self.rotation_degrees / 90) ^ 2;
            let source = &mut Arc::make_mut(turns).spreads[index];
            source.seam = Some(1.0 - seam);
            let boxes = &mut self.manual_content_boxes;
            [boxes.left, boxes.right] = source.flipped(self.rotation_degrees).boxes;
        }
        let boxes = &self.manual_content_boxes;
        if self.manual_split.is_none() && (boxes.left.is_some() || boxes.right.is_some()) {
            self.box_seam = Some(seam);
        }
    }

    pub fn rotate_to(&mut self, degrees: u16) {
        let degrees = degrees % 360;
        let old = self.rotation_degrees;
        if old == degrees {
            return;
        }
        let mut source = self.turns.as_deref().cloned().unwrap_or_default();
        let boxes = &mut self.manual_content_boxes;
        let placement = &mut self.placement_overrides;
        if source.full.map(|r| r.turned(old, 1.0)) != boxes.full {
            source.full = boxes.full;
        }
        if source.zones.turned(old) != self.manual_zones {
            source.zones = std::mem::take(&mut self.manual_zones);
        }
        // Only the opposite turn (index ^ 2) can supply a vertical cut on this axis.
        let from = usize::from(old / 90);
        let to = usize::from(degrees / 90);
        let active = Spread {
            kept: match self.layout_override {
                PageLayout::KeepLeft | PageLayout::KeepRight => {
                    std::mem::take(&mut self.layout_override)
                }
                _ => PageLayout::Auto,
            },
            split: self.manual_split,
            seam: self.box_seam,
            boxes: [boxes.left, boxes.right],
            placement: [placement.left, placement.right],
        };
        if source.spreads[from ^ 2].flipped(old) != active {
            source.spreads[from ^ 2] = Spread::default();
            source.spreads[from] = active;
        }
        let mut next = std::mem::take(&mut source.spreads[to]);
        if next == Spread::default() {
            next = source.spreads[to ^ 2].flipped(degrees);
        }
        if next.kept != PageLayout::Auto {
            self.layout_override = next.kept;
        }
        self.manual_split = next.split;
        self.box_seam = next.seam;
        [boxes.left, boxes.right] = next.boxes;
        [placement.left, placement.right] = next.placement;
        boxes.full = source.full.map(|r| r.turned(degrees, 1.0));
        self.manual_zones = source.zones.turned(degrees);
        self.rotation_degrees = degrees;
        if source.full == boxes.full {
            source.full = None;
        }
        if source.zones == self.manual_zones {
            source.zones = ManualZones::default();
        }
        self.turns = (source != Turns::default()).then(|| Arc::new(source));
    }

    /// Takes what `other` places on the page by coordinates, or nothing if it turns the page
    /// otherwise. Every other choice stays.
    pub fn take_geometry(&mut self, other: Self) {
        let other = if other.rotation_degrees == self.rotation_degrees {
            other
        } else {
            Self::default()
        };
        self.turns = other.turns;
        self.box_seam = other.box_seam;
        self.manual_split = other.manual_split;
        self.manual_skew_degrees = other.manual_skew_degrees;
        self.manual_content_boxes = other.manual_content_boxes;
        self.manual_zones = other.manual_zones;
    }

    /// Whether both turn the page alike and place the same things on it by coordinates.
    pub fn same_geometry(&self, other: &Self) -> bool {
        self.rotation_degrees == other.rotation_degrees
            && self.turns == other.turns
            && self.box_seam == other.box_seam
            && self.manual_split == other.manual_split
            && self.manual_skew_degrees == other.manual_skew_degrees
            && self.manual_content_boxes == other.manual_content_boxes
            && self.manual_zones == other.manual_zones
    }

    fn detection_signature(&self) -> Value {
        json!({
            "layoutOverride": self.layout_override,
            "rotationDegrees": self.rotation_degrees,
            "manualSplit": self.manual_split,
            "manualSkewDegrees": self.manual_skew_degrees,
            "manualZones": self.manual_zones,
        })
    }

    fn calibration_signature(&self) -> Value {
        json!({
            "excluded": self.excluded,
            "manualContentBoxes": self.manual_content_boxes,
            "placementOverrides": self.placement_overrides,
        })
    }
}

/// The document's scan cleanup choices. Defaults are `DEFAULT_SCAN_CLEANUP_PREFERENCES` with the
/// document's layout and output on Auto.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub preserve_original_quality: bool,
    pub layout_mode: LayoutMode,
    pub output_mode: OutputMode,
    pub binarization: Binarization,
    pub normalize_illumination: bool,
    pub thickness: i8,
    pub crop: bool,
    pub match_page_size: bool,
    pub page_alignment: Alignment,
    pub margins_mm: Margins,
    pub despeckle_level: Despeckle,
    pub auto_dewarp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_dewarp_depth: Option<f64>,
    pub reading_order: ReadingOrder,
    pub skip_blank_pages: bool,
    /// Document-wide page override defaults inherited by every page without its own entry (`pageOverrideDefaults`).
    #[serde(default, skip_serializing_if = "PageOverride::is_default")]
    pub page_override_defaults: PageOverride,
    /// Keyed by page number. A page equal to the inherited defaults has no entry.
    pub page_overrides: BTreeMap<u32, PageOverride>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            preserve_original_quality: false,
            layout_mode: LayoutMode::Auto,
            output_mode: OutputMode::Auto,
            binarization: Binarization::Auto,
            normalize_illumination: true,
            thickness: 0,
            crop: true,
            match_page_size: true,
            page_alignment: Alignment::Ink,
            margins_mm: Margins::default(),
            despeckle_level: Despeckle::Normal,
            auto_dewarp: false,
            auto_dewarp_depth: None,
            reading_order: ReadingOrder::Auto,
            skip_blank_pages: false,
            page_override_defaults: PageOverride::default(),
            page_overrides: BTreeMap::new(),
        }
    }
}

/// Scope for copying one page's settings across the document (`TScanCleanupApplyScope`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyScope {
    #[default]
    All,
    Selected,
    FromHere,
    EveryOther,
}

impl CopyScope {
    pub const ALL: &[Self] = &[Self::All, Self::Selected, Self::FromHere, Self::EveryOther];
}

impl Options {
    /// `getScanCleanupPageOverride` with document-wide `page_override_defaults`, borrowed without cloning.
    pub fn page_ref(&self, page: u32) -> &PageOverride {
        self.page_overrides
            .get(&page)
            .unwrap_or(&self.page_override_defaults)
    }

    /// `getScanCleanupPageOverride` with document-wide `page_override_defaults`.
    pub fn page(&self, page: u32) -> PageOverride {
        self.page_ref(page).clone()
    }

    /// `PageOverride::same_geometry` on every page.
    pub fn same_geometry(&self, other: &Self) -> bool {
        self.page_override_defaults
            .same_geometry(&other.page_override_defaults)
            && self
                .page_overrides
                .keys()
                .chain(other.page_overrides.keys())
                .all(|page| self.page(*page).same_geometry(&other.page(*page)))
    }

    /// `setScanCleanupPageOverride`: a page equal to the inherited defaults keeps no entry, and its
    /// margins are kept only where they differ from the document's (when defaults do not override them).
    pub fn set_page(&mut self, page: u32, mut value: PageOverride) {
        if value.margins_mm == Some(self.margins_mm)
            && self.page_override_defaults.margins_mm.is_none()
        {
            value.margins_mm = None;
        }
        if value == self.page_override_defaults {
            self.page_overrides.remove(&page);
        } else {
            self.page_overrides.insert(page, value);
        }
    }

    pub fn edit_page(&mut self, page: u32, edit: impl FnOnce(&mut PageOverride)) {
        let mut value = self.page(page);
        let old = self.page_ref(page);
        edit(&mut value);
        if old.manual_split.is_some()
            && value.manual_split.is_none()
            && old.rotation_degrees == value.rotation_degrees
        {
            value.box_seam = None;
        }
        self.set_page(page, value);
    }

    /// Applies one per-page edit to every page in `pages`.
    pub fn edit_pages(
        &mut self,
        pages: impl IntoIterator<Item = u32>,
        mut edit: impl FnMut(&mut PageOverride),
    ) {
        for page in pages {
            self.edit_page(page, &mut edit);
        }
    }

    /// Applies one per-page edit to every page in the document via `page_override_defaults`,
    /// updating existing sparse overrides in place and pruning entries that now match the defaults.
    pub fn edit_all_pages(&mut self, mut edit: impl FnMut(&mut PageOverride)) {
        let mut defaults = self.page_override_defaults.clone();
        edit(&mut defaults);
        if defaults.margins_mm == Some(self.margins_mm) {
            defaults.margins_mm = None;
        }
        let existing: Vec<u32> = self.page_overrides.keys().copied().collect();
        self.page_override_defaults = defaults;
        for page in existing {
            let mut value = self.page(page);
            edit(&mut value);
            self.set_page(page, value);
        }
    }

    /// Copies `leader`'s effective settings to `scope` (`applyLeaderOverrides`).
    pub fn copy_page_to_scope(
        &mut self,
        leader: u32,
        total_pages: u32,
        selected: &[u32],
        scope: CopyScope,
    ) {
        let mut source = self.page(leader);
        // A measured fold belongs to one sheet, even when its crop is copied.
        source.box_seam = None;
        if let Some(turns) = &mut source.turns {
            for spread in &mut Arc::make_mut(turns).spreads {
                spread.seam = None;
            }
        }
        if source.margins_mm == Some(self.margins_mm) {
            source.margins_mm = None;
        }
        match scope {
            CopyScope::All => {
                self.page_override_defaults = source;
                self.page_overrides.clear();
            }
            CopyScope::Selected => {
                for &page in selected {
                    if (1..=total_pages).contains(&page) {
                        self.set_page(page, source.clone());
                    }
                }
            }
            CopyScope::FromHere => {
                for page in leader.clamp(1, total_pages.max(1))..=total_pages {
                    self.set_page(page, source.clone());
                }
            }
            CopyScope::EveryOther => {
                let start = if leader % 2 == 1 { 1 } else { 2 };
                for page in (start..=total_pages).step_by(2) {
                    self.set_page(page, source.clone());
                }
            }
        }
    }

    /// The first edit of a page copies all defaults. Only a field that differs from
    /// its old default is a page-specific choice when the book setting changes.
    pub fn set_document_layout(&mut self, layout_mode: LayoutMode) {
        self.layout_mode = layout_mode;
        let inherited = self.page_override_defaults.layout_override;
        let matching = match layout_mode {
            LayoutMode::ForceSingle => PageLayout::Single,
            LayoutMode::ForceTwoPage => PageLayout::Spread,
            LayoutMode::Auto => PageLayout::Auto,
        };
        self.edit_all_pages(|page| {
            if page.layout_override == inherited || page.layout_override == matching {
                page.layout_override = PageLayout::Auto;
            }
        });
    }

    pub fn set_document_margins(&mut self, margins: Margins) {
        self.margins_mm = margins.clamped();
        let inherited = self.page_override_defaults.margins_mm;
        self.edit_all_pages(|page| {
            if page.margins_mm == inherited {
                page.margins_mm = None;
            }
        });
    }

    pub fn set_document_output(&mut self, mode: OutputMode) {
        self.preserve_original_quality = false;
        self.output_mode = mode;
        let inherited = self.page_override_defaults.output_mode_override;
        if inherited.is_some() {
            self.edit_all_pages(|page| {
                if page.output_mode_override == inherited {
                    page.output_mode_override = None;
                }
            });
        }
    }

    /// Resets `pages` so they inherit `page_override_defaults` again.
    pub fn reset_pages(&mut self, pages: impl IntoIterator<Item = u32>) {
        for page in pages {
            self.page_overrides.remove(&page);
        }
    }

    /// The engine's `settings`: what Electron's `toPlainScanCleanupOptions` serializes.
    pub fn engine_settings(&self) -> Value {
        serde_json::to_value(self).expect("scan cleanup options serialize")
    }

    /// `createScanCleanupDetectionSignature`: equal for two option sets detection measures alike.
    pub fn detection_signature(&self) -> String {
        #[cfg(test)]
        DETECTION_SIGNATURE_CALLS.with(|calls| calls.set(calls.get() + 1));
        let defaults = self.page_override_defaults.detection_signature();
        let pages: Vec<(u32, Value)> = self
            .page_overrides
            .iter()
            .map(|(page, value)| (*page, value.detection_signature()))
            .filter(|(_, signature)| *signature != defaults)
            .collect();
        let lossless = self.preserve_original_quality;
        json!({
            "pagePlanRecipeEpoch": PAGE_PLAN_EPOCH,
            "document": {
                "layoutMode": self.layout_mode,
                "preserveOriginalQuality": lossless,
                "crop": self.crop,
                "normalizeIllumination": !lossless && self.normalize_illumination,
                "autoDewarp": !lossless && self.auto_dewarp,
                "autoDewarpDepth": self.auto_dewarp_depth,
                "pageOverrideDefaults": defaults,
            },
            "pageOverrides": pages,
        })
        .to_string()
    }

    /// `createScanCleanupPlacementAnchorCalibrationSignature`.
    pub fn calibration_signature(&self) -> String {
        let defaults = self.page_override_defaults.calibration_signature();
        let pages: Vec<(u32, Value)> = self
            .page_overrides
            .iter()
            .map(|(page, value)| (*page, value.calibration_signature()))
            .filter(|(_, signature)| *signature != defaults)
            .collect();
        json!({
            "printFrameEpoch": PRINT_FRAME_EPOCH,
            "matchPageSize": self.match_page_size,
            "pageAlignment": self.page_alignment,
            "crop": self.crop,
            "defaults": defaults,
            "pageOverrides": pages,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `desktop/tests/fixtures/scan-settings.json` holds the `settings` Electron's renderer sends for
    /// each case (`scripts/export-scan-settings.mjs`); the native options write the same value.
    #[test]
    fn engine_settings_match_electron() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/scan-settings.json")).unwrap();
        let cases = fixture.as_array().unwrap();
        let built = cases_built();
        assert_eq!(cases.len(), built.len());
        for (case, (name, mut options)) in cases.iter().zip(built) {
            // Electron's fixtures predate Auto and explicitly store left-to-right.
            if options.reading_order == ReadingOrder::Auto {
                options.reading_order = ReadingOrder::Ltr;
            }
            assert_eq!(case["name"], name);
            assert_eq!(
                numeric(options.engine_settings()),
                numeric(case["settings"].clone()),
                "{name}"
            );
            assert_eq!(
                options.detection_signature() == Options::default().detection_signature(),
                case["sameDetection"] == true,
                "{name}: detection signature"
            );
            assert_eq!(
                options.calibration_signature() == Options::default().calibration_signature(),
                case["sameCalibration"] == true,
                "{name}: calibration signature"
            );
        }
    }

    /// JSON numbers as the engine reads them: `5` and `5.0` are one value.
    fn numeric(value: Value) -> Value {
        match value {
            Value::Number(n) => json!(n.as_f64().unwrap()),
            Value::Array(items) => Value::Array(items.into_iter().map(numeric).collect()),
            Value::Object(map) => map.into_iter().map(|(k, v)| (k, numeric(v))).collect(),
            other => other,
        }
    }

    /// The same cases `export-scan-settings.mjs` builds, in order.
    fn cases_built() -> Vec<(&'static str, Options)> {
        let mut cases = vec![("defaults", Options::default())];
        cases.push((
            "wolf",
            Options {
                binarization: Binarization::Wolf,
                ..Default::default()
            },
        ));
        cases.push((
            "sauvola-bw",
            Options {
                binarization: Binarization::Sauvola,
                output_mode: OutputMode::Bw,
                ..Default::default()
            },
        ));
        cases.push((
            "mixed",
            Options {
                output_mode: OutputMode::Mixed,
                ..Default::default()
            },
        ));
        let mut crop = Options::default();
        crop.edit_page(2, |page| {
            page.manual_content_boxes.full = Some(Rect {
                rotation_degrees: 0,
                x_normalized: 0.1,
                y_normalized: 0.125,
                width_normalized: 0.75,
                height_normalized: 0.5,
            })
        });
        cases.push(("manual-crop", crop));
        let mut turned = Options::default();
        turned.edit_page(3, |page| {
            page.rotate_to(90);
            page.layout_override = PageLayout::Spread;
            page.manual_split = Some(Split {
                x_normalized: 0.5,
                rotation_degrees: 90,
            });
            page.output_mode_override = Some(OutputMode::Grayscale);
        });
        cases.push(("turned-spread", turned));
        let mut redundant = Options::default();
        redundant.edit_page(4, |page| page.margins_mm = Some(Margins::default()));
        cases.push(("redundant-page", redundant));
        let document = Options {
            layout_mode: LayoutMode::ForceTwoPage,
            margins_mm: Margins::all(8.0),
            preserve_original_quality: true,
            match_page_size: false,
            page_alignment: Alignment::Center,
            despeckle_level: Despeckle::Aggressive,
            thickness: -2,
            skip_blank_pages: true,
            reading_order: ReadingOrder::Rtl,
            ..Default::default()
        };
        cases.push(("document", document));
        cases
    }

    #[test]
    fn turn_restore_keeps_the_physical_leaf() {
        for (side, opposite) in [
            (PageLayout::KeepLeft, PageLayout::KeepRight),
            (PageLayout::KeepRight, PageLayout::KeepLeft),
        ] {
            let mut page = PageOverride {
                layout_override: side,
                ..Default::default()
            };
            page.rotate_to(180);
            assert_eq!(page.layout_override, opposite);
            page.rotate_to(90);
            assert_eq!(page.layout_override, PageLayout::Auto);
            page.rotate_to(0);
            assert_eq!(page.layout_override, side);
        }
    }

    #[test]
    fn turning_a_page_preserves_each_axis_and_exact_coordinates() {
        let mut page = PageOverride {
            manual_split: Some(Split {
                x_normalized: 0.4,
                rotation_degrees: 0,
            }),
            manual_skew_degrees: Some(2.5),
            ..Default::default()
        };
        page.manual_content_boxes.left = Some(Rect {
            rotation_degrees: 0,
            x_normalized: 0.07,
            y_normalized: 0.13,
            width_normalized: 0.2,
            height_normalized: 0.6,
        });
        page.placement_overrides.left = Some(Alignment::Center);
        let original = page.clone();
        page.rotate_to(180);
        assert_eq!(page.manual_skew_degrees, Some(2.5));
        assert_eq!(page.manual_split.unwrap().x_normalized, 0.6);
        let right = page.manual_content_boxes.right.unwrap();
        assert_eq!(right.rotation_degrees, 180);
        assert!((right.x_normalized - 0.13).abs() < 1e-12);
        assert!((right.y_normalized - 0.27).abs() < 1e-12);
        assert_eq!(page.placement_overrides.right, Some(Alignment::Center));
        page.rotate_to(90);
        assert!(page.manual_split.is_none() && page.manual_content_boxes.is_empty());
        assert!(page.placement_overrides.is_empty());
        let wire = json!(page);
        assert!(wire["manualSplit"].is_null());
        assert!(wire.get("turns").is_none() && wire.get("boxSeam").is_none());
        page.rotate_to(0);
        assert_eq!(page, original);
        page.rotate_to(90);
        let cut = Split {
            x_normalized: 0.31,
            rotation_degrees: 90,
        };
        page.manual_split = Some(cut);
        page.rotate_to(0);
        assert_eq!(page.manual_split, original.manual_split);
        assert_eq!(page.manual_content_boxes, original.manual_content_boxes);
        page.rotate_to(270);
        assert_eq!(page.manual_split.unwrap().x_normalized, 0.69);
        page.rotate_to(90);
        assert_eq!(page.manual_split, Some(cut));

        let mut automatic = original;
        automatic.manual_split = None;
        automatic.box_seam = Some(0.39);
        let mut turned = automatic.clone();
        turned.rotate_to(180);
        let x = turned.manual_content_boxes.right.unwrap().x_normalized;
        assert!((x - 0.12).abs() < 1e-12);
        turned.rotate_to(0);
        assert_eq!(turned, automatic);
    }

    #[test]
    fn document_turn_keeps_default_and_individual_full_boxes() {
        let mut options = Options::default();
        let rect = Rect {
            rotation_degrees: 0,
            x_normalized: 0.11,
            y_normalized: 0.12,
            width_normalized: 0.43,
            height_normalized: 0.37,
        };
        options.edit_all_pages(|p| p.manual_content_boxes.full = Some(rect));
        options.edit_page(2, |p| {
            p.manual_content_boxes.full.as_mut().unwrap().x_normalized = 0.17
        });
        let original = options.clone();
        options.edit_all_pages(|p| p.rotate_to(90));
        for n in [1, 2] {
            let r = options.page(n).manual_content_boxes.full.unwrap();
            assert_eq!(r.rotation_degrees, 90);
            assert_eq!((r.width_normalized, r.height_normalized), (0.37, 0.43));
            assert!((r.x_normalized - 0.51).abs() < 1e-12);
            assert_eq!(r.y_normalized, if n == 1 { 0.11 } else { 0.17 });
        }
        for angle in [180, 270, 0] {
            options.edit_all_pages(|p| p.rotate_to(angle));
        }
        assert_eq!(options, original);
    }

    #[test]
    fn turn_restore_copied_half_uses_each_pages_automatic_fold() {
        let mut options = Options::default();
        options.edit_page(1, |p| {
            p.box_seam = Some(0.60);
            p.manual_content_boxes.left = Some(Rect {
                rotation_degrees: 0,
                x_normalized: 0.05,
                y_normalized: 0.1,
                width_normalized: 0.2,
                height_normalized: 0.8,
            });
        });
        options.copy_page_to_scope(1, 2, &[], CopyScope::All);
        options.edit_all_pages(|p| p.rotate_to(180));
        for (number, fold) in [(1, 0.40), (2, 0.55)] {
            options.edit_page(number, |p| p.measured_fold(fold));
            let crop = options.page(number).manual_content_boxes.right.unwrap();
            let x = fold + crop.x_normalized;
            assert!((x - 0.75).abs() < 1e-12, "page {number} started at {x}");
        }
    }

    #[test]
    fn copy_page_to_all_sets_page_override_defaults_and_changes_detection_signature() {
        let mut options = Options::default();
        options.edit_page(2, |page| {
            page.rotate_to(90);
            page.layout_override = PageLayout::Spread;
        });
        options.edit_page(4, |page| page.excluded = true);
        let before_sig = options.detection_signature();

        options.copy_page_to_scope(2, 6, &[2], CopyScope::All);
        assert!(options.page_overrides.is_empty());
        assert_eq!(options.page_override_defaults.rotation_degrees, 90);
        assert_eq!(
            options.page_override_defaults.layout_override,
            PageLayout::Spread
        );
        assert_eq!(options.page(1).rotation_degrees, 90);
        assert_eq!(options.page(5).layout_override, PageLayout::Spread);
        assert_ne!(options.detection_signature(), before_sig);
        let serialized = options.engine_settings();
        assert_eq!(serialized["pageOverrideDefaults"]["rotationDegrees"], 90);
    }

    #[test]
    fn copy_page_to_selected_from_here_and_every_other_populates_exact_pages() {
        let mut options = Options::default();
        options.edit_page(2, |page| page.layout_override = PageLayout::Single);
        options.copy_page_to_scope(2, 6, &[2, 4, 5], CopyScope::Selected);
        assert_eq!(options.page(1).layout_override, PageLayout::Auto);
        assert_eq!(options.page(4).layout_override, PageLayout::Single);
        assert_eq!(options.page(5).layout_override, PageLayout::Single);
        assert_eq!(options.page(6).layout_override, PageLayout::Auto);

        let mut from_here = Options::default();
        from_here.edit_page(3, |page| page.excluded = true);
        from_here.copy_page_to_scope(3, 5, &[3], CopyScope::FromHere);
        assert!(!from_here.page(2).excluded);
        assert!(
            from_here.page(3).excluded && from_here.page(4).excluded && from_here.page(5).excluded
        );

        let mut every_other = Options::default();
        every_other.edit_page(2, |page| page.rotate_to(180));
        every_other.copy_page_to_scope(2, 6, &[2], CopyScope::EveryOther);
        assert_eq!(every_other.page(1).rotation_degrees, 0);
        assert_eq!(every_other.page(2).rotation_degrees, 180);
        assert_eq!(every_other.page(3).rotation_degrees, 0);
        assert_eq!(every_other.page(4).rotation_degrees, 180);
        assert_eq!(every_other.page(6).rotation_degrees, 180);
    }

    #[test]
    fn manual_zones_serialize_invalidate_detection_and_turn_with_the_page() {
        let mut options = Options::default();
        let default_sig = options.detection_signature();
        let zone = PictureZone {
            polygon: ZonePolygon::rectangle(0.2, 0.3, 0.4, 0.25, 0),
            layer: PictureZoneLayer::Painter2,
        };
        let fill_zone = ZonePolygon::rectangle(0.05, 0.05, 0.1, 0.1, 0);
        options.edit_page(2, |page| {
            page.manual_zones.picture.push(zone.clone());
            page.manual_zones.fill.push(fill_zone.clone());
        });
        assert_ne!(options.detection_signature(), default_sig);

        let serialized = options.engine_settings();
        assert_eq!(
            serialized["pageOverrides"]["2"]["manualZones"]["picture"][0]["layer"],
            "painter2"
        );
        assert_eq!(
            serialized["pageOverrides"]["2"]["manualZones"]["picture"][0]["polygon"]["points"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        assert_eq!(
            serialized["pageOverrides"]["2"]["manualZones"]["fill"][0]["rotationDegrees"],
            0
        );

        let mut page = options.page(2);
        page.rotate_to(90);
        let picture = &page.manual_zones.picture[0];
        assert_eq!(picture.layer, zone.layer);
        assert_eq!(picture.polygon.rotation_degrees, 90);
        assert_eq!(
            picture.polygon.points[0],
            ZonePoint {
                x_normalized: 0.7,
                y_normalized: 0.2
            }
        );
        assert_eq!(
            page.manual_zones.fill[0].points[0],
            ZonePoint {
                x_normalized: 0.95,
                y_normalized: 0.05
            }
        );
        page.rotate_to(0);
        assert_eq!(page, options.page(2));
    }
}
