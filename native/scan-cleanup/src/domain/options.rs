use crate::domain::geometry::PageHalf;
use crate::ink_consistency::PageInkConsistencyContext;
use crate::text_tone::TextToneDiagnostics;
use scan_primitives::Rect;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Extend leaf-local edges over visible page marks, in the caller's units.
/// The leaf is [x, y, width, height]. Marks and content are [left, top, right, bottom].
pub fn annotation_bounds(
    content: [f64; 4],
    [x, y, w, h]: [f64; 4],
    marks: impl Iterator<Item = [f64; 4]>,
) -> Option<[f64; 4]> {
    marks.fold(None, |area, [l, t, r, b]| {
        let (l, t, r, b) = (
            (l - x).max(0.),
            (t - y).max(0.),
            (r - x).min(w),
            (b - y).min(h),
        );
        if r <= l || b <= t {
            return area;
        }
        let area = area.unwrap_or(content);
        Some([
            area[0].min(l),
            area[1].min(t),
            area[2].max(r),
            area[3].max(b),
        ])
    })
}

pub const DEFAULT_MAX_PIXELS: u64 = 160_000_000;
pub const DEFAULT_MAX_DIMENSION: u32 = 40_000;
pub const MIN_THICKNESS: i8 = -5;
pub const MAX_THICKNESS: i8 = 5;
pub const THICKNESS_GRAY_STEP: i16 = 4;

fn default_normalize_illumination() -> bool {
    true
}

fn default_max_pixels() -> u64 {
    DEFAULT_MAX_PIXELS
}

fn default_max_dimension() -> u32 {
    DEFAULT_MAX_DIMENSION
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum BinarizationMode {
    Otsu,
    Sauvola,
    Wolf,
    #[default]
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum DespeckleLevel {
    Off,
    Cautious,
    #[default]
    Normal,
    Aggressive,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutMode {
    #[default]
    Auto,
    #[serde(rename = "force-single", alias = "single")]
    Single,
    PageWithOffcut,
    KeepLeft,
    KeepRight,
    #[serde(rename = "force-two-page", alias = "two-page")]
    TwoPage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum OrthogonalRotation {
    #[default]
    None,
    Clockwise90,
    Clockwise180,
    Clockwise270,
}

impl OrthogonalRotation {
    fn from_degrees(degrees: u16) -> Option<Self> {
        match degrees {
            0 => Some(Self::None),
            90 => Some(Self::Clockwise90),
            180 => Some(Self::Clockwise180),
            270 => Some(Self::Clockwise270),
            _ => None,
        }
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::None => 0,
            Self::Clockwise90 => 90,
            Self::Clockwise180 => 180,
            Self::Clockwise270 => 270,
        }
    }
}

impl Serialize for OrthogonalRotation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u16(self.degrees())
    }
}

impl<'de> Deserialize<'de> for OrthogonalRotation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RotationValue {
            Number(u16),
            LegacyString(String),
        }

        let value = RotationValue::deserialize(deserializer)?;
        let degrees = match value {
            RotationValue::Number(degrees) => degrees,
            RotationValue::LegacyString(degrees) => degrees
                .parse()
                .map_err(|_| serde::de::Error::custom("rotation must be 0, 90, 180, or 270"))?,
        };
        Self::from_degrees(degrees)
            .ok_or_else(|| serde::de::Error::custom("rotation must be 0, 90, 180, or 270"))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum OutputMode {
    #[default]
    Bw,
    Mixed,
    Grayscale,
    Color,
    Auto,
}

/// Output mode after automatic selection. `Auto` belongs to authored settings
/// and cannot cross into the render stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResolvedOutputMode {
    Bw,
    Mixed,
    Grayscale,
    Color,
}

impl ResolvedOutputMode {
    pub(crate) fn as_output_mode(self) -> OutputMode {
        self.into()
    }
}

impl From<OutputMode> for ResolvedOutputMode {
    fn from(mode: OutputMode) -> Self {
        match mode {
            OutputMode::Bw | OutputMode::Auto => Self::Bw,
            OutputMode::Mixed => Self::Mixed,
            OutputMode::Grayscale => Self::Grayscale,
            OutputMode::Color => Self::Color,
        }
    }
}

impl From<ResolvedOutputMode> for OutputMode {
    fn from(mode: ResolvedOutputMode) -> Self {
        match mode {
            ResolvedOutputMode::Bw => Self::Bw,
            ResolvedOutputMode::Mixed => Self::Mixed,
            ResolvedOutputMode::Grayscale => Self::Grayscale,
            ResolvedOutputMode::Color => Self::Color,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PageAlignment {
    TopLeft,
    #[default]
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    /// Content lands where the source ink sat, using the caller's per-half
    /// normalized anchor. Without an anchor this is exactly `TopCenter`: the
    /// anchor is the whole difference, and a page the caller could not measure
    /// must not move relative to the pages it is bound with.
    Ink,
}

impl PageAlignment {
    pub fn offset(self, available_width: usize, available_height: usize) -> (usize, usize) {
        let x = match self {
            Self::TopLeft | Self::CenterLeft | Self::BottomLeft => 0,
            Self::TopCenter | Self::Center | Self::BottomCenter | Self::Ink => available_width / 2,
            Self::TopRight | Self::CenterRight | Self::BottomRight => available_width,
        };
        let y = match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight | Self::Ink => 0,
            Self::CenterLeft | Self::Center | Self::CenterRight => available_height / 2,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => available_height,
        };
        (x, y)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ManualContentBoxes {
    pub full: Option<NormalizedRect>,
    pub left: Option<NormalizedRect>,
    pub right: Option<NormalizedRect>,
}

impl ManualContentBoxes {
    pub(crate) fn is_empty(&self) -> bool {
        self.full.is_none() && self.left.is_none() && self.right.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct AutomaticSkewDegrees {
    pub full: Option<f64>,
    pub left: Option<f64>,
    pub right: Option<f64>,
}

impl AutomaticSkewDegrees {
    fn is_empty(&self) -> bool {
        self.full.is_none() && self.left.is_none() && self.right.is_none()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizedSplit {
    #[serde(rename = "xNormalized")]
    pub x: f64,
    #[serde(rename = "rotationDegrees")]
    pub rotation: OrthogonalRotation,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizedRect {
    #[serde(rename = "xNormalized")]
    pub x: f64,
    #[serde(rename = "yNormalized")]
    pub y: f64,
    #[serde(rename = "widthNormalized")]
    pub width: f64,
    #[serde(rename = "heightNormalized")]
    pub height: f64,
    #[serde(rename = "rotationDegrees")]
    pub rotation: OrthogonalRotation,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizedZonePoint {
    #[serde(rename = "xNormalized")]
    pub x: f64,
    #[serde(rename = "yNormalized")]
    pub y: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormalizedZonePolygon {
    pub points: Vec<NormalizedZonePoint>,
    #[serde(rename = "rotationDegrees")]
    pub rotation: OrthogonalRotation,
}

const MANUAL_ZONE_MAX: usize = 256;
const POLYGON_POINT_MAX: usize = 64;
const MANUAL_ZONE_POINT_MAX: usize = 8_192;
const POLYGON_EPSILON: f64 = 1e-9;
pub const MANUAL_SPLIT_MIN: f64 = 0.02;
pub const MANUAL_SPLIT_MAX: f64 = 0.98;
/// Complements computed as `1 - x` in a different f64 rounding order can
/// overshoot 1.0 by ~1e-16; a sub-nanometer tolerance rejects real geometry
/// errors while accepting float noise. Keep this value aligned with the
/// TypeScript normalized geometry contract.
pub const SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON: f64 = 1e-9;
const POLYGON_AREA_EPSILON: f64 = 1e-12;

fn polygon_cross(a: NormalizedZonePoint, b: NormalizedZonePoint, c: NormalizedZonePoint) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn point_on_segment(
    point: NormalizedZonePoint,
    start: NormalizedZonePoint,
    end: NormalizedZonePoint,
) -> bool {
    polygon_cross(start, end, point).abs() <= POLYGON_EPSILON
        && point.x >= start.x.min(end.x) - POLYGON_EPSILON
        && point.x <= start.x.max(end.x) + POLYGON_EPSILON
        && point.y >= start.y.min(end.y) - POLYGON_EPSILON
        && point.y <= start.y.max(end.y) + POLYGON_EPSILON
}

fn segments_intersect(
    a: NormalizedZonePoint,
    b: NormalizedZonePoint,
    c: NormalizedZonePoint,
    d: NormalizedZonePoint,
) -> bool {
    let ab_c = polygon_cross(a, b, c);
    let ab_d = polygon_cross(a, b, d);
    let cd_a = polygon_cross(c, d, a);
    let cd_b = polygon_cross(c, d, b);
    ((ab_c > POLYGON_EPSILON && ab_d < -POLYGON_EPSILON)
        || (ab_c < -POLYGON_EPSILON && ab_d > POLYGON_EPSILON))
        && ((cd_a > POLYGON_EPSILON && cd_b < -POLYGON_EPSILON)
            || (cd_a < -POLYGON_EPSILON && cd_b > POLYGON_EPSILON))
        || point_on_segment(c, a, b)
        || point_on_segment(d, a, b)
        || point_on_segment(a, c, d)
        || point_on_segment(b, c, d)
}

impl NormalizedZonePolygon {
    fn has_valid_geometry(&self) -> bool {
        if self.points.len() < 3 || self.points.len() > POLYGON_POINT_MAX {
            return false;
        }
        let mut twice_area = 0.0;
        for index in 0..self.points.len() {
            let point = self.points[index];
            let next = self.points[(index + 1) % self.points.len()];
            let dx = next.x - point.x;
            let dy = next.y - point.y;
            if dx * dx + dy * dy <= POLYGON_EPSILON * POLYGON_EPSILON {
                return false;
            }
            twice_area += point.x * next.y - next.x * point.y;
        }
        for first in 0..self.points.len() {
            for second in first + 1..self.points.len() {
                let dx = self.points[second].x - self.points[first].x;
                let dy = self.points[second].y - self.points[first].y;
                if dx * dx + dy * dy <= POLYGON_EPSILON * POLYGON_EPSILON {
                    return false;
                }
            }
        }
        if twice_area.abs() <= POLYGON_AREA_EPSILON {
            return false;
        }
        for first in 0..self.points.len() {
            for second in first + 1..self.points.len() {
                if second == first + 1 || (first == 0 && second == self.points.len() - 1) {
                    continue;
                }
                if segments_intersect(
                    self.points[first],
                    self.points[(first + 1) % self.points.len()],
                    self.points[second],
                    self.points[(second + 1) % self.points.len()],
                ) {
                    return false;
                }
            }
        }
        true
    }

    pub fn resolve(&self, width: usize, height: usize) -> scan_primitives::Polygon {
        scan_primitives::Polygon {
            points: self
                .points
                .iter()
                .map(|point| {
                    scan_primitives::Point::new(point.x * width as f64, point.y * height as f64)
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PictureZoneLayer {
    Eraser1,
    #[default]
    Painter2,
    Eraser3,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PictureZone {
    pub polygon: NormalizedZonePolygon,
    #[serde(default)]
    pub layer: PictureZoneLayer,
}

/// Manual mask overrides use ScanTailor's stable three-pass ordering:
/// ERASER1 (force binary), PAINTER2 (force picture), then ERASER3 and fill
/// zones (force binary). Array order therefore cannot change layer priority.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ManualZones {
    pub picture: Vec<PictureZone>,
    pub fill: Vec<NormalizedZonePolygon>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct PlacementOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<PageAlignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<PageAlignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<PageAlignment>,
}

/// Where `ink` places one leaf. `yNormalized` is how far down the margin box
/// the leaf's ink top goes, as a fraction of the box's height. `x` names a
/// source landmark and where its print frame puts it, as a signed physical
/// offset from the usable canvas midpoint. Either axis may be absent; an
/// absent axis keeps the ordinary Ink behaviour on it. The caller owns the
/// measurement and the document-wide calibration behind both; native only
/// places what it is told.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlacementAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y_normalized: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<PlacementAnchorX>,
}

impl PlacementAnchor {
    /// A vertical-only anchor, the shape every anchor had before print
    /// frames.
    pub fn vertical(y_normalized: f64) -> Self {
        Self {
            y_normalized: Some(y_normalized),
            x: None,
        }
    }
}

/// The print-frame landmark a horizontal anchor names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrintLandmarkKind {
    BodyLeft,
    BodyRight,
    HeadCenter,
}

/// A point on the entire upright source sheet, normalized on its width and
/// height.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SheetPoint {
    pub x_normalized: f64,
    pub y_normalized: f64,
}

/// A horizontal Ink anchor: the source landmark lands this many physical
/// points from the usable canvas midpoint.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlacementAnchorX {
    pub source: SheetPoint,
    pub target_offset_points: f64,
    pub landmark: PrintLandmarkKind,
}

/// The largest horizontal anchor offset a physical page can use, in points.
pub const MAX_PLACEMENT_OFFSET_POINTS: f64 = 14_400.0;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct PlacementAnchors {
    pub full: Option<PlacementAnchor>,
    pub left: Option<PlacementAnchor>,
    pub right: Option<PlacementAnchor>,
}

impl PlacementAnchors {
    fn is_empty(&self) -> bool {
        self.full.is_none() && self.left.is_none() && self.right.is_none()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DewarpOptions {
    /// Directrix points use source-rotated page coordinates: after the page's
    /// orthogonal rotation, before region placement, deskew, dewarp, or crop.
    pub top_curve: Vec<scan_primitives::Point>,
    pub bottom_curve: Vec<scan_primitives::Point>,
    #[serde(default)]
    pub depth: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct MarginsMm {
    pub left_mm: f64,
    pub top_mm: f64,
    pub right_mm: f64,
    pub bottom_mm: f64,
}

impl Default for MarginsMm {
    fn default() -> Self {
        Self {
            left_mm: 5.0,
            top_mm: 5.0,
            right_mm: 5.0,
            bottom_mm: 5.0,
        }
    }
}

impl MarginsMm {
    pub fn values(self) -> [f64; 4] {
        [self.left_mm, self.top_mm, self.right_mm, self.bottom_mm]
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ExperimentalOptions {
    pub auto_dewarp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_dewarp_depth: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedTextToneDiagnostics {
    pub full: Option<TextToneDiagnostics>,
    pub left: Option<TextToneDiagnostics>,
    pub right: Option<TextToneDiagnostics>,
}

impl ResolvedTextToneDiagnostics {
    pub fn for_half(self, half: PageHalf) -> Option<TextToneDiagnostics> {
        match half {
            PageHalf::Full => self.full,
            PageHalf::Left => self.left,
            PageHalf::Right => self.right,
        }
    }

    fn is_empty(&self) -> bool {
        self.full.is_none() && self.left.is_none() && self.right.is_none()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupOptions {
    pub dpi: f64,
    pub source_dpi: Option<f64>,
    #[serde(default)]
    pub source_has_bilevel_layer: bool,
    pub source_background_dpi: Option<f64>,
    /// The trusted MRC selection mask is known to be an incomplete ink
    /// carrier (the producer authored a full-resolution background and left
    /// detail there). Mixed composition keeps that background underneath and
    /// stays safe; bilevel output must not adopt the selection as its ink.
    #[serde(default)]
    pub trusted_selection_incomplete: bool,
    /// Set by the batch adapter only after both extracted source-MRC layers
    /// pass their aspect-ratio and format checks. A bare trusted selection is
    /// useful as analysis evidence, but cannot authorize publishing the JPX.
    #[serde(skip)]
    pub trusted_mrc_source_available: bool,
    /// Batch-derived stroke prior and this page's uncropped producer-mask
    /// sample. This is runtime state, never caller-authored manifest input.
    #[serde(skip)]
    pub page_ink_consistency: Option<PageInkConsistencyContext>,
    pub requested_render_dpi: Option<f64>,
    /// Optional preview tile in normalized final intrinsic-output space.
    pub render_crop: Option<NormalizedRect>,
    #[serde(default)]
    pub binarization: BinarizationMode,
    #[serde(default)]
    pub thickness: i8,
    #[serde(default = "default_normalize_illumination")]
    pub normalize_illumination: bool,
    pub despeckle: bool,
    #[serde(default)]
    pub despeckle_level: DespeckleLevel,
    pub output_mode: OutputMode,
    /// Locked Auto representation decision. `None` preserves native policy for
    /// an explicitly selected Mixed mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_soft_alpha_foreground: Option<bool>,
    #[serde(default, skip_serializing_if = "ResolvedTextToneDiagnostics::is_empty")]
    pub resolved_text_tone_diagnostics: ResolvedTextToneDiagnostics,
    /// Internal detail-tile replay. The full leaf owns capture-quality
    /// decisions; tile histograms can contain only a few letters or margin.
    #[serde(skip)]
    #[doc(hidden)]
    pub capture_detail_replay: Option<bool>,
    #[serde(default)]
    pub ocr_mode: bool,
    /// OCR-only raster preparation: detect light text on a dark page and
    /// otherwise pass the source raster through without scan cleanup.
    #[serde(default)]
    pub ocr_polarity_only: bool,
    #[serde(default)]
    pub layout: LayoutMode,
    /// The source PDF page is exactly two of the document's other pages side
    /// by side, as a spread export lays out facing pages. It holds for the
    /// page as authored, before any orthogonal rotation.
    #[serde(default)]
    pub facing_pair_geometry: bool,
    #[serde(rename = "manualSplit")]
    pub manual_split_x: Option<NormalizedSplit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_split: Option<NormalizedSplit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_skew_degrees: Option<f64>,
    #[serde(default)]
    pub manual_content_boxes: ManualContentBoxes,
    #[serde(default)]
    #[serde(skip_serializing_if = "AutomaticSkewDegrees::is_empty")]
    pub automatic_skew_degrees: AutomaticSkewDegrees,
    #[serde(default)]
    #[serde(skip_serializing_if = "ManualContentBoxes::is_empty")]
    pub automatic_content_boxes: ManualContentBoxes,
    /// Likely non-surplus content boxes used for matched-size voting. Never
    /// trims pixels from the exported crop.
    #[serde(default)]
    #[serde(skip_serializing_if = "ManualContentBoxes::is_empty")]
    pub size_voting_content_boxes: ManualContentBoxes,
    /// Annotations a reader sees on the page, on the page frame under its
    /// rotation. The automatic content boxes reach over them.
    #[serde(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub annotation_rects: Vec<NormalizedRect>,
    #[serde(default)]
    pub manual_zones: ManualZones,
    /// Only the initial scan detection needs evidence for the book plan.
    #[serde(skip)]
    pub measure_paper: bool,
    /// The book plan selected this physical paper and its original origin.
    #[serde(skip)]
    pub original_paper: Option<crate::protocol::manifest_v3::DocumentCanvas>,
    pub crop_content: bool,
    pub match_page_size: bool,
    pub page_alignment: PageAlignment,
    #[serde(default)]
    pub placement_overrides: PlacementOverrides,
    #[serde(default)]
    #[serde(skip_serializing_if = "PlacementAnchors::is_empty")]
    pub placement_anchors: PlacementAnchors,
    /// The page plan's measured source-space cleanup geometry: owned vertical
    /// acquisition marks and the certified cut's leaf boundaries. A direct
    /// request without it measures the same geometry from canonical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cleanup_geometry: Option<crate::domain::source_geometry::SourceCleanupGeometry>,
    #[serde(rename = "margins")]
    pub margins_mm: Option<MarginsMm>,
    #[serde(skip)]
    pub margins_pixels: Option<[f64; 4]>,
    pub dewarp: Option<DewarpOptions>,
    #[serde(default)]
    pub experimental: ExperimentalOptions,
    #[serde(rename = "rotationDegrees")]
    #[serde(default)]
    pub rotation: OrthogonalRotation,
    #[serde(default)]
    pub excluded: bool,
    #[serde(default)]
    pub skip_blank_pages: bool,
    #[serde(default = "default_max_pixels")]
    pub max_pixels: u64,
    #[serde(rename = "maxDimensionPx")]
    #[serde(default = "default_max_dimension")]
    pub max_dimension: u32,
    // Original explicit monochrome selection; not a resolved Auto leaf.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explicitly_requested_bw: bool,
    /// Scan pixels per inch for each placement pixel per inch: above 1 only
    /// after `at_scan_resolution` recognized a placeholder placement. Runtime
    /// state, never caller-authored manifest input.
    #[serde(skip, default = "unit_scale")]
    pub placement_scale: f64,
    /// Margin units shared by the crops that set the matched paper.
    #[serde(skip)]
    pub cropped_margin_scale: Option<f64>,
}

fn unit_scale() -> f64 {
    1.0
}

/// A PDF that places a scan at one pixel per point says nothing about the
/// scan's resolution. No book page is longer than half a metre, so such a
/// placement on a longer page is taken as a placeholder.
const PLACEHOLDER_DPI: f64 = 72.0;
const PLAUSIBLE_PAGE_LONG_SIDE_MM: f64 = 500.0;
/// Preserve the physical dimensions of small, high-resolution book scans.
const MAX_PLAUSIBLE_SCAN_DPI: f64 = 2400.0;
/// The resolution a placeholder scan is taken at: the archival default, or
/// the finer one when even that leaves the page longer than half a metre.
const PLACEHOLDER_SCAN_DPI: [f64; 2] = [300.0, 600.0];

/// Ratio between analysis units and PDF placement units. Very small boxes
/// can describe thousands of real pixels at tens of thousands of DPI.
pub fn scan_placement_scale(long_points: f64, source_dpi: f64) -> f64 {
    placeholder_scan_dpi(source_dpi, long_points * 25.4 / 72.).map_or(1., |dpi| dpi / source_dpi)
}

fn placeholder_scan_dpi(source_dpi: f64, long_side_mm: f64) -> Option<f64> {
    // Give an implausibly dense placement up to 1024 real samples along
    // its long side at the 150 DPI analysis ceiling, without upsampling.
    let inches = long_side_mm / 25.4;
    if source_dpi > MAX_PLAUSIBLE_SCAN_DPI && inches * 150. < 1024. {
        return Some((inches * source_dpi * 150. / 1024.).max(150.));
    }
    if (source_dpi - PLACEHOLDER_DPI).abs() > 0.5 || long_side_mm <= PLAUSIBLE_PAGE_LONG_SIDE_MM {
        return None;
    }
    let pixels = long_side_mm / 25.4 * source_dpi;
    Some(
        PLACEHOLDER_SCAN_DPI
            .into_iter()
            .find(|dpi| pixels / dpi * 25.4 <= PLAUSIBLE_PAGE_LONG_SIDE_MM)
            .unwrap_or(PLACEHOLDER_SCAN_DPI[1]),
    )
}

impl Default for CleanupOptions {
    fn default() -> Self {
        Self {
            dpi: 300.0,
            source_dpi: None,
            source_has_bilevel_layer: false,
            source_background_dpi: None,
            trusted_selection_incomplete: false,
            trusted_mrc_source_available: false,
            page_ink_consistency: None,
            requested_render_dpi: None,
            render_crop: None,
            binarization: BinarizationMode::Auto,
            thickness: 0,
            normalize_illumination: true,
            despeckle: true,
            despeckle_level: DespeckleLevel::Normal,
            output_mode: OutputMode::Bw,
            prefer_soft_alpha_foreground: None,
            resolved_text_tone_diagnostics: ResolvedTextToneDiagnostics::default(),
            explicitly_requested_bw: false,
            capture_detail_replay: None,
            ocr_mode: false,
            ocr_polarity_only: false,
            layout: LayoutMode::Auto,
            facing_pair_geometry: false,
            manual_split_x: None,
            automatic_split: None,
            manual_skew_degrees: None,
            manual_content_boxes: ManualContentBoxes::default(),
            measure_paper: false,
            original_paper: None,
            automatic_skew_degrees: AutomaticSkewDegrees::default(),
            automatic_content_boxes: ManualContentBoxes::default(),
            size_voting_content_boxes: ManualContentBoxes::default(),
            annotation_rects: Vec::new(),
            manual_zones: ManualZones::default(),
            crop_content: true,
            match_page_size: true,
            page_alignment: PageAlignment::TopCenter,
            placement_overrides: PlacementOverrides::default(),
            placement_anchors: PlacementAnchors::default(),
            source_cleanup_geometry: None,
            margins_mm: Some(MarginsMm::default()),
            margins_pixels: None,
            dewarp: None,
            experimental: ExperimentalOptions::default(),
            rotation: OrthogonalRotation::None,
            excluded: false,
            skip_blank_pages: false,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_dimension: DEFAULT_MAX_DIMENSION,
            placement_scale: 1.0,
            cropped_margin_scale: None,
        }
    }
}

impl CleanupOptions {
    /// Matches the pinned `ocr_polarity_only` preview options contract where
    /// normal pages pass their unrotated source gray plane straight through.
    pub(crate) fn is_pinned_ocr_polarity_only(&self) -> bool {
        self.ocr_mode
            && self.ocr_polarity_only
            && self.output_mode == OutputMode::Bw
            && self.rotation == OrthogonalRotation::None
            && matches!(self.layout, LayoutMode::Single)
            && !self.facing_pair_geometry
            && !self.has_split_evidence()
            && self.render_crop.is_none()
            && !self.crop_content
            && !self.match_page_size
            && !self.excluded
            && !self.skip_blank_pages
            && !self.source_has_bilevel_layer
            && self.source_background_dpi.is_none()
            && !self.trusted_selection_incomplete
            && !self.trusted_mrc_source_available
            && self.page_ink_consistency.is_none()
            && self.binarization == BinarizationMode::Auto
            && self.thickness == 0
            && !self.normalize_illumination
            && !self.despeckle
            && self.prefer_soft_alpha_foreground.is_none()
            && self.resolved_text_tone_diagnostics.is_empty()
            && self.manual_skew_degrees.is_none()
            && self.automatic_skew_degrees.is_empty()
            && self.manual_content_boxes.is_empty()
            && self.automatic_content_boxes.is_empty()
            && self.size_voting_content_boxes.is_empty()
            && self.manual_zones.picture.is_empty()
            && self.manual_zones.fill.is_empty()
            && self.page_alignment != PageAlignment::Ink
            && self.placement_overrides.full.is_none()
            && self.placement_overrides.left.is_none()
            && self.placement_overrides.right.is_none()
            && self.placement_anchors.is_empty()
            && self.source_cleanup_geometry.is_none()
            && self
                .margins_mm
                .is_none_or(|margins| margins.values() == [0.0; 4])
            && self.margins_pixels.is_none()
            && self.dewarp.is_none()
            && !self.experimental.auto_dewarp
            && self.placement_scale == 1.0
    }

    pub fn effective_despeckle_level(&self) -> DespeckleLevel {
        if self.despeckle {
            self.despeckle_level
        } else {
            DespeckleLevel::Off
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.max_pixels > DEFAULT_MAX_PIXELS {
            return Err(format!(
                "maxPixels must not exceed the default raster guardrail of {DEFAULT_MAX_PIXELS}"
            ));
        }
        if self.max_dimension > DEFAULT_MAX_DIMENSION {
            return Err(format!(
                "maxDimensionPx must not exceed the default raster guardrail of {DEFAULT_MAX_DIMENSION}"
            ));
        }
        if !self.dpi.is_finite() || self.dpi <= 0.0 {
            return Err("DPI must be positive and finite".into());
        }
        if self
            .source_dpi
            .is_some_and(|dpi| !dpi.is_finite() || dpi <= 0.0)
            || self
                .source_background_dpi
                .is_some_and(|dpi| !dpi.is_finite() || dpi <= 0.0)
            || self
                .requested_render_dpi
                .is_some_and(|dpi| !dpi.is_finite() || dpi <= 0.0)
        {
            return Err("Source and requested render DPI must be positive and finite".into());
        }
        if !(MIN_THICKNESS..=MAX_THICKNESS).contains(&self.thickness) {
            return Err(format!(
                "Text thickness must be between {MIN_THICKNESS} and {MAX_THICKNESS}"
            ));
        }
        for (label, margins) in [
            ("millimeter", self.margins_mm.map(MarginsMm::values)),
            ("pixel", self.margins_pixels),
        ] {
            if let Some(margins) = margins {
                if !margins
                    .into_iter()
                    .all(|margin| margin.is_finite() && margin >= 0.0)
                {
                    return Err(format!(
                        "All {label} margins must be finite and nonnegative"
                    ));
                }
            }
        }
        if let Some(dewarp) = &self.dewarp {
            if !dewarp.depth.is_finite()
                || dewarp
                    .top_curve
                    .iter()
                    .chain(&dewarp.bottom_curve)
                    .any(|point| !point.x.is_finite() || !point.y.is_finite())
            {
                return Err("Dewarp curves and depth must contain only finite values".into());
            }
            crate::dewarp::DewarpModel::from_options(dewarp).map_err(|error| error.to_string())?;
        }
        if let Some(split) = self.manual_split_x {
            if !split.x.is_finite()
                || !(MANUAL_SPLIT_MIN..=MANUAL_SPLIT_MAX).contains(&split.x)
                || split.rotation != self.rotation
            {
                return Err(
                    format!(
                        "Manual split x must be between {MANUAL_SPLIT_MIN} and {MANUAL_SPLIT_MAX} and authored under the page rotation"
                    ),
                );
            }
        }
        if let Some(split) = self.automatic_split {
            if !split.x.is_finite()
                || !(-SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                    ..=1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON)
                    .contains(&split.x)
                || split.rotation != self.rotation
            {
                return Err(
                    "Automatic split must be normalized and authored under the page rotation"
                        .into(),
                );
            }
        }
        if let Some(angle) = self.manual_skew_degrees {
            if !angle.is_finite() || !(-15.0..=15.0).contains(&angle) {
                return Err(
                    "Manual skew angle must be finite and between -15 and 15 degrees".into(),
                );
            }
        }
        for angle in [
            self.automatic_skew_degrees.full,
            self.automatic_skew_degrees.left,
            self.automatic_skew_degrees.right,
        ]
        .into_iter()
        .flatten()
        {
            if !angle.is_finite() || !(-15.0..=15.0).contains(&angle) {
                return Err(
                    "Automatic skew evidence must be finite and between -15 and 15 degrees".into(),
                );
            }
        }
        for diagnostics in [
            self.resolved_text_tone_diagnostics.full,
            self.resolved_text_tone_diagnostics.left,
            self.resolved_text_tone_diagnostics.right,
        ]
        .into_iter()
        .flatten()
        {
            diagnostics.validate()?;
        }
        if let Some(depth) = self.experimental.auto_dewarp_depth {
            if !depth.is_finite() || !(0.5..=4.0).contains(&depth) {
                return Err("Automatic dewarp depth must be finite and between 0.5 and 4.0".into());
            }
        }
        for (label, rect) in [
            ("render crop", self.render_crop),
            ("manual full content box", self.manual_content_boxes.full),
            ("manual left content box", self.manual_content_boxes.left),
            ("manual right content box", self.manual_content_boxes.right),
            (
                "automatic full content box",
                self.automatic_content_boxes.full,
            ),
            (
                "automatic left content box",
                self.automatic_content_boxes.left,
            ),
            (
                "automatic right content box",
                self.automatic_content_boxes.right,
            ),
            (
                "size voting full content box",
                self.size_voting_content_boxes.full,
            ),
            (
                "size voting left content box",
                self.size_voting_content_boxes.left,
            ),
            (
                "size voting right content box",
                self.size_voting_content_boxes.right,
            ),
        ]
        .into_iter()
        .chain((self.annotation_rects.iter()).map(|rect| ("annotation rectangle", Some(*rect))))
        .filter_map(|(label, rect)| rect.map(|rect| (label, rect)))
        {
            if ![rect.x, rect.y, rect.width, rect.height]
                .into_iter()
                .all(f64::is_finite)
                || rect.x < -SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.y < -SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.width <= 0.0
                || rect.height <= 0.0
                || rect.x > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.y > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.width > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.height > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.x + rect.width > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.y + rect.height > 1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                || rect.rotation != self.rotation
            {
                return Err(format!(
                    "{label} must be positive, bounded, and authored under the page rotation \
                     (x={}, y={}, width={}, height={}, rotation={:?}, page rotation={:?})",
                    rect.x, rect.y, rect.width, rect.height, rect.rotation, self.rotation,
                ));
            }
        }
        for (label, anchor) in [
            ("full", self.placement_anchors.full),
            ("left", self.placement_anchors.left),
            ("right", self.placement_anchors.right),
        ]
        .into_iter()
        .filter_map(|(label, anchor)| anchor.map(|anchor| (label, anchor)))
        {
            let normalized = |value: f64| {
                value.is_finite()
                    && (-SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                        ..=1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON)
                        .contains(&value)
            };
            if anchor.y_normalized.is_none() && anchor.x.is_none() {
                return Err(format!("{label} placement anchor needs an x or y axis"));
            }
            if let Some(value) = anchor.y_normalized {
                if !normalized(value) {
                    return Err(format!(
                        "{label} placement anchor must be finite and normalized (yNormalized={value})",
                    ));
                }
            }
            if let Some(x) = anchor.x {
                if !normalized(x.source.x_normalized)
                    || !normalized(x.source.y_normalized)
                    || !x.target_offset_points.is_finite()
                    || x.target_offset_points.abs() > MAX_PLACEMENT_OFFSET_POINTS
                {
                    return Err(format!(
                        "{label} horizontal placement anchor needs a normalized source point and a finite physical offset",
                    ));
                }
            }
        }
        if let Some(geometry) = &self.source_cleanup_geometry {
            geometry.validate(self.rotation, self.automatic_split.map(|split| split.x))?;
        }
        let zone_count = self.manual_zones.picture.len() + self.manual_zones.fill.len();
        let point_count = self
            .manual_zones
            .picture
            .iter()
            .map(|zone| zone.polygon.points.len())
            .chain(
                self.manual_zones
                    .fill
                    .iter()
                    .map(|polygon| polygon.points.len()),
            )
            .sum::<usize>();
        if zone_count > MANUAL_ZONE_MAX || point_count > MANUAL_ZONE_POINT_MAX {
            return Err("Manual zones exceed the supported collection bounds".into());
        }
        for polygon in self
            .manual_zones
            .picture
            .iter()
            .map(|zone| &zone.polygon)
            .chain(&self.manual_zones.fill)
        {
            if !polygon.has_valid_geometry()
                || polygon.rotation != self.rotation
                || polygon.points.iter().any(|point| {
                    !point.x.is_finite()
                        || !point.y.is_finite()
                        || !(-SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                            ..=1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON)
                            .contains(&point.x)
                        || !(-SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON
                            ..=1.0 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON)
                            .contains(&point.y)
                })
            {
                return Err("Manual zone polygons must be finite, bounded, non-degenerate, simple, and authored under the page rotation".into());
            }
        }
        Ok(())
    }

    pub fn source_dpi(&self) -> f64 {
        self.source_dpi.unwrap_or(self.dpi)
    }

    pub fn source_background_dpi(&self) -> f64 {
        self.source_background_dpi.unwrap_or(self.source_dpi())
    }

    /// Whether the page's glyphs come from a source bilevel stencil — either a
    /// pure 1-bit scan (CCITT/JBIG2 with no tonal background) or a compact MRC
    /// scan whose foreground stencil is laid over a coarser tonal background.
    /// Such glyphs carry no antialiased edge samples; soft edges on the
    /// analysis grid only show the stencil being downsampled, so they are no
    /// reason to keep the text continuous-tone.
    pub fn source_glyphs_are_bilevel(&self) -> bool {
        self.source_has_bilevel_layer
            && self
                .source_background_dpi
                .is_none_or(|dpi| dpi.is_finite() && dpi > 0.0 && dpi < self.source_dpi())
    }

    pub fn requested_render_dpi(&self) -> f64 {
        self.requested_render_dpi.unwrap_or(self.dpi)
    }

    /// The resolution this page's pixels are placed at in its PDF: the unit of
    /// every point and every resolution reported back to the caller.
    pub(crate) fn placement_dpi(&self) -> f64 {
        self.dpi / self.placement_scale
    }

    /// Margins belong to the output paper. A scan stored at one pixel per
    /// point may be fitted onto an ordinary sheet alongside other pages.
    /// Only a canvas that itself uses placeholder units needs the correction.
    pub(crate) fn matched_margin_scale(&self, width_points: f64, height_points: f64) -> f64 {
        if let Some(scale) = self.cropped_margin_scale {
            return scale;
        }
        let source_dpi = self.source_dpi() / self.placement_scale;
        scan_placement_scale(width_points.max(height_points), source_dpi)
    }

    /// These options measured at the scan's own resolution, for a page raster
    /// of `width` by `height` pixels at `dpi`. A placeholder placement (see
    /// `PLACEHOLDER_DPI`) would make every physical window, from millimetre
    /// margins to text-line gaps, four times too small for its glyphs; the
    /// scan is measured at `PLACEHOLDER_SCAN_DPI` instead, while points stay
    /// in placement units through `placement_dpi`.
    pub(crate) fn at_scan_resolution(&self, width: usize, height: usize) -> CleanupOptions {
        let source_dpi = self.source_dpi();
        let page_long_side_mm = width.max(height) as f64 / self.dpi * 25.4;
        let Some(scan_dpi) = placeholder_scan_dpi(source_dpi, page_long_side_mm) else {
            return self.clone();
        };
        // Ratios to the source resolution first, so a raster rendered at it
        // measures at exactly the scan resolution.
        let at_scan = |dpi: f64| dpi / source_dpi * scan_dpi;
        CleanupOptions {
            dpi: at_scan(self.dpi),
            source_dpi: Some(scan_dpi),
            source_background_dpi: self.source_background_dpi.map(at_scan),
            requested_render_dpi: self.requested_render_dpi.map(at_scan),
            placement_scale: scan_dpi / source_dpi,
            ..self.clone()
        }
    }

    pub fn resolved_render_crop(&self, width: usize, height: usize) -> Option<Rect> {
        let crop = self.render_crop?;
        if width == 0 || height == 0 {
            return None;
        }
        // Clamp each origin into the raster before deriving its extent, so a
        // crop the validator's tolerance admits at the far edge keeps one pixel.
        let left = ((crop.x * width as f64).floor() as usize).min(width - 1);
        let top = ((crop.y * height as f64).floor() as usize).min(height - 1);
        let right = ((crop.x + crop.width) * width as f64).ceil() as usize;
        let bottom = ((crop.y + crop.height) * height as f64).ceil() as usize;
        Some(Rect::new(
            left as f64,
            top as f64,
            (right.clamp(left + 1, width) - left) as f64,
            (bottom.clamp(top + 1, height) - top) as f64,
        ))
    }

    /// Converts derived raster geometry into allocation-safe dimensions.
    ///
    /// Input options are validated independently, but combinations such as a
    /// finite millimetre margin and DPI can still overflow while producing
    /// pixel geometry. Keep that distinction explicit: non-finite derived
    /// geometry is an invalid request, while finite geometry beyond the
    /// configured raster bounds is too large to render.
    pub(crate) fn validate_derived_raster_dimensions(
        &self,
        width: f64,
        height: f64,
    ) -> Result<(usize, usize), DerivedRasterError> {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(DerivedRasterError::Invalid(
                "Derived raster geometry must be positive and finite".into(),
            ));
        }
        let width = width.ceil();
        let height = height.ceil();
        if width > usize::MAX as f64 || height > usize::MAX as f64 {
            return Err(DerivedRasterError::TooLarge(
                "Derived raster dimensions exceed cleanup guardrails".into(),
            ));
        }
        let (width, height) = (width as usize, height as usize);
        let pixels = (width as u64).checked_mul(height as u64).ok_or_else(|| {
            DerivedRasterError::TooLarge(
                "Derived raster pixel product exceeds cleanup guardrails".to_owned(),
            )
        })?;
        if width > self.max_dimension as usize
            || height > self.max_dimension as usize
            || pixels > self.max_pixels
        {
            return Err(DerivedRasterError::TooLarge(format!(
                "Derived raster {width}x{height} exceeds cleanup guardrails"
            )));
        }
        Ok((width, height))
    }

    pub fn placement_override_for(&self, half: PageHalf) -> Option<PageAlignment> {
        match half {
            PageHalf::Full => self.placement_overrides.full,
            PageHalf::Left => self.placement_overrides.left,
            PageHalf::Right => self.placement_overrides.right,
        }
    }

    pub fn placement_for(&self, half: PageHalf) -> PageAlignment {
        self.placement_override_for(half)
            .unwrap_or(self.page_alignment)
    }

    pub fn placement_anchor_for(&self, half: PageHalf) -> Option<PlacementAnchor> {
        match half {
            PageHalf::Full => self.placement_anchors.full,
            PageHalf::Left => self.placement_anchors.left,
            PageHalf::Right => self.placement_anchors.right,
        }
    }

    pub fn resolved_split_x(&self, analysis_width: usize) -> Option<f64> {
        self.manual_split_x
            .or(self.automatic_split)
            .map(|split| split.x * analysis_width as f64)
    }

    pub fn has_split_evidence(&self) -> bool {
        self.manual_split_x.is_some() || self.automatic_split.is_some()
    }

    /// The spread cut this request pins is the page plan's automatic
    /// decision, not an operator's: Auto, or the force-two-page layout the
    /// planner pins an Auto-detected spread with, carrying `automaticSplit`
    /// and no manual split. It stays subject to cut certification.
    pub fn pins_automatic_spread_split(&self) -> bool {
        self.manual_split_x.is_none()
            && self.automatic_split.is_some()
            && !self.ocr_mode
            && matches!(self.layout, LayoutMode::Auto | LayoutMode::TwoPage)
    }

    /// The sealed leaf boundaries of a pinned automatic spread cut, when the
    /// page plan's source geometry carries them for this request.
    pub(crate) fn sealed_leaf_boundaries(
        &self,
    ) -> Option<crate::domain::source_geometry::CertifiedLeafBoundaries> {
        if !self.pins_automatic_spread_split() {
            return None;
        }
        self.source_cleanup_geometry.as_ref()?.leaf_boundaries
    }

    /// Leaf content boxes are leaf-local, so they hold only on the leaves the
    /// plan measured them on. A pinned automatic spread cut without its
    /// sealed boundaries is re-certified from canonical pixels, which may
    /// move the leaf edges; its automatic crops are re-measured on the
    /// certified leaves instead of reused. Operator boxes keep their
    /// authority.
    pub(crate) fn without_unsealed_automatic_crops(&self) -> Option<Self> {
        if !self.pins_automatic_spread_split()
            || self.sealed_leaf_boundaries().is_some()
            || self.automatic_content_boxes.is_empty()
        {
            return None;
        }
        let mut options = self.clone();
        options.automatic_content_boxes = ManualContentBoxes::default();
        options.size_voting_content_boxes = ManualContentBoxes::default();
        Some(options)
    }

    pub fn resolved_manual_content_for(
        &self,
        half: PageHalf,
        analysis_width: usize,
        analysis_height: usize,
    ) -> Option<Rect> {
        let normalized = match half {
            PageHalf::Full => self.manual_content_boxes.full,
            PageHalf::Left => self.manual_content_boxes.left,
            PageHalf::Right => self.manual_content_boxes.right,
        }?;
        Some(Rect::new(
            normalized.x * analysis_width as f64,
            normalized.y * analysis_height as f64,
            normalized.width * analysis_width as f64,
            normalized.height * analysis_height as f64,
        ))
    }

    pub fn automatic_skew_for(&self, half: PageHalf) -> Option<f64> {
        match half {
            PageHalf::Full => self.automatic_skew_degrees.full,
            PageHalf::Left => self.automatic_skew_degrees.left,
            PageHalf::Right => self.automatic_skew_degrees.right,
        }
    }

    /// Whether `half` has likely surplus excluded from matched-size voting
    /// (with no manual box override), so fitting it must not shrink its spread neighbour.
    pub(crate) fn has_size_voting_surplus(
        &self,
        half: PageHalf,
        diagnostics: Option<&crate::protocol::manifest_v3::ContentDiagnostics>,
    ) -> bool {
        let (manual, voting) = match half {
            PageHalf::Full => (
                self.manual_content_boxes.full,
                self.size_voting_content_boxes.full,
            ),
            PageHalf::Left => (
                self.manual_content_boxes.left,
                self.size_voting_content_boxes.left,
            ),
            PageHalf::Right => (
                self.manual_content_boxes.right,
                self.size_voting_content_boxes.right,
            ),
        };
        manual.is_none()
            && (voting.is_some() || diagnostics.is_some_and(|d| d.size_voting_bounds.is_some()))
    }

    pub fn resolved_content_for(
        &self,
        half: PageHalf,
        analysis_width: usize,
        analysis_height: usize,
    ) -> Option<Rect> {
        self.resolved_manual_content_for(half, analysis_width, analysis_height)
            .or_else(|| {
                let normalized = match half {
                    PageHalf::Full => self.automatic_content_boxes.full,
                    PageHalf::Left => self.automatic_content_boxes.left,
                    PageHalf::Right => self.automatic_content_boxes.right,
                }?;
                Some(Rect::new(
                    normalized.x * analysis_width as f64,
                    normalized.y * analysis_height as f64,
                    normalized.width * analysis_width as f64,
                    normalized.height * analysis_height as f64,
                ))
            })
    }

    /// The automatic `content` box of a leaf, reaching over the annotations
    /// that stand on the leaf. An operator's own box stays as drawn. `region`
    /// is the leaf on the page of `full` pixels; the boxes are leaf-local.
    pub(crate) fn content_over_annotations(
        &self,
        half: PageHalf,
        region: Rect,
        (full_width, full_height): (usize, usize),
        content: Rect,
    ) -> Rect {
        if (self.resolved_manual_content_for(half, full_width, full_height)).is_some() {
            return content;
        }
        let (w, h) = (full_width as f64, full_height as f64);
        let Some([x, y, r, b]) = annotation_bounds(
            [content.x, content.y, content.right(), content.bottom()],
            [region.x, region.y, region.width, region.height],
            self.annotation_rects
                .iter()
                .map(|m| [m.x * w, m.y * h, (m.x + m.width) * w, (m.y + m.height) * h]),
        ) else {
            return content;
        };
        Rect::new(x, y, r - x, b - y)
    }

    /// Whether the operator placed a manual content box, manual picture/fill
    /// zone, or annotation rectangle intersecting this leaf `region` on a sheet
    /// of `(full_width, full_height)` pixels.
    pub(crate) fn has_leaf_manual_override(
        &self,
        half: PageHalf,
        region: Rect,
        (full_width, full_height): (usize, usize),
    ) -> bool {
        if self
            .resolved_manual_content_for(half, full_width, full_height)
            .is_some()
        {
            return true;
        }
        let full_w = full_width as f64;
        let full_h = full_height as f64;
        if self.annotation_rects.iter().any(|rect| {
            let left = (rect.x * full_w - region.x).max(0.0);
            let top = (rect.y * full_h - region.y).max(0.0);
            let right = ((rect.x + rect.width) * full_w - region.x).min(region.width);
            let bottom = ((rect.y + rect.height) * full_h - region.y).min(region.height);
            right > left && bottom > top
        }) {
            return true;
        }
        let polygon_on_region = |polygon: &NormalizedZonePolygon| {
            if polygon.points.is_empty() {
                return false;
            }
            let (mut left, mut top) = (f64::INFINITY, f64::INFINITY);
            let (mut right, mut bottom) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            for point in &polygon.points {
                let x = point.x * full_w;
                let y = point.y * full_h;
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
            }
            left < region.right() && right > region.x && top < region.bottom() && bottom > region.y
        };
        self.manual_zones
            .picture
            .iter()
            .any(|zone| polygon_on_region(&zone.polygon))
            || self.manual_zones.fill.iter().any(polygon_on_region)
    }
}

#[derive(Debug)]
pub(crate) enum DerivedRasterError {
    Invalid(String),
    TooLarge(String),
}

impl std::fmt::Display for DerivedRasterError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::TooLarge(message) => formatter.write_str(message),
        }
    }
}

#[cfg(test)]
#[path = "options_tests.rs"]
mod tests;
