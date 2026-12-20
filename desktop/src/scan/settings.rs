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
use std::collections::BTreeMap;

/// `SCAN_CLEANUP_MARGIN_MAX_MM`.
pub const MARGIN_MAX_MM: f64 = 25.0;
/// `SCAN_CLEANUP_PAGE_PLAN_RECIPE_EPOCH` and `SCAN_CLEANUP_PRINT_FRAME_EPOCH`.
const PAGE_PLAN_EPOCH: u32 = 2;
const PRINT_FRAME_EPOCH: u32 = 2;

macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $id:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            #[default]
            $(#[serde(rename = $id)] $variant),+
        }

        impl $name {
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
    ReadingOrder { Ltr = "ltr", Rtl = "rtl" }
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
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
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

/// Per-half values (`manualContentBoxes`, `placementOverrides`): absent halves are omitted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PerHalf<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<T>,
}

impl<T> Default for PerHalf<T> {
    fn default() -> Self {
        Self {
            full: None,
            left: None,
            right: None,
        }
    }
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

/// One page's own choices (`IScanCleanupPageOverride` as `createScanCleanupPageOverride` normalizes it:
/// empty collections omitted). Picture and fill zones are not offered yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageOverride {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margins_mm: Option<Margins>,
    #[serde(default, skip_serializing_if = "PerHalf::is_empty")]
    pub placement_overrides: PerHalf<Alignment>,
}

impl Default for PageOverride {
    /// `DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE`.
    fn default() -> Self {
        Self {
            rotation_degrees: 0,
            layout_override: PageLayout::Auto,
            excluded: false,
            manual_split: None,
            manual_skew_degrees: None,
            output_mode_override: None,
            manual_content_boxes: PerHalf::default(),
            margins_mm: None,
            placement_overrides: PerHalf::default(),
        }
    }
}

impl PageOverride {
    /// Turns the page; geometry measured on the old turn no longer applies and is dropped, as the
    /// codecs refuse a box or a cut whose rotation differs from the page's.
    pub fn rotate_to(&mut self, degrees: u16) {
        let degrees = degrees % 360;
        if degrees == self.rotation_degrees {
            return;
        }
        self.rotation_degrees = degrees;
        self.manual_split = None;
        self.manual_content_boxes = PerHalf::default();
    }

    fn detection_signature(&self) -> Value {
        json!({
            "layoutOverride": self.layout_override,
            "rotationDegrees": self.rotation_degrees,
            "manualSplit": self.manual_split,
            "manualSkewDegrees": self.manual_skew_degrees,
            "manualZones": {"picture": [], "fill": []},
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
    /// Keyed by page number. A page equal to the defaults has no entry.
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
            reading_order: ReadingOrder::Ltr,
            skip_blank_pages: false,
            page_overrides: BTreeMap::new(),
        }
    }
}

impl Options {
    /// `getScanCleanupPageOverride` without document-wide page defaults.
    pub fn page(&self, page: u32) -> PageOverride {
        self.page_overrides.get(&page).cloned().unwrap_or_default()
    }

    /// `setScanCleanupPageOverride`: a page equal to the defaults keeps no entry, and its margins are
    /// kept only where they differ from the document's.
    pub fn set_page(&mut self, page: u32, mut value: PageOverride) {
        if value.margins_mm == Some(self.margins_mm) {
            value.margins_mm = None;
        }
        if value == PageOverride::default() {
            self.page_overrides.remove(&page);
        } else {
            self.page_overrides.insert(page, value);
        }
    }

    pub fn edit_page(&mut self, page: u32, edit: impl FnOnce(&mut PageOverride)) {
        let mut value = self.page(page);
        edit(&mut value);
        self.set_page(page, value);
    }

    /// The engine's `settings`: what Electron's `toPlainScanCleanupOptions` serializes.
    pub fn engine_settings(&self) -> Value {
        serde_json::to_value(self).expect("scan cleanup options serialize")
    }

    /// `createScanCleanupDetectionSignature`: equal for two option sets detection measures alike.
    pub fn detection_signature(&self) -> String {
        let defaults = PageOverride::default().detection_signature();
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
                "marginsMm": self.margins_mm,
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
        let defaults = PageOverride::default().calibration_signature();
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
        for (case, (name, options)) in cases.iter().zip(built) {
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
    fn turning_a_page_drops_geometry_measured_on_the_old_turn() {
        let mut page = PageOverride {
            manual_split: Some(Split {
                x_normalized: 0.4,
                rotation_degrees: 0,
            }),
            ..Default::default()
        };
        page.manual_content_boxes.left = Some(Rect {
            rotation_degrees: 0,
            x_normalized: 0.0,
            y_normalized: 0.0,
            width_normalized: 0.5,
            height_normalized: 1.0,
        });
        page.rotate_to(180);
        assert_eq!(page.rotation_degrees, 180);
        assert!(page.manual_split.is_none() && page.manual_content_boxes.is_empty());
    }
}
