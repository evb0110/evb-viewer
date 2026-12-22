//! Scan cleanup settings panel: Document and Page tabs, owned GPUI controls,
//! findings cards, mixed-scope edits, and keyboard-navigable rows.

use super::super::Viewer;
use super::{
    Act, EditScope, Row, SettingsTab, Side, ZoneKind, ZoneToolMode,
    overlays::{FIXED_ALIGNMENTS, NUDGE, clamp_split_x, zone_layer_key},
    preview::{PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_STEP},
    text,
};
use crate::{
    ocr::session::fill,
    scan::{
        findings::{self, FindingAnswer},
        job::{
            Layout, MatchedSizeEntry, MatchedSizeReview, PageRecord, SizeReviewAxes,
            SizeReviewRole, matched_size_signature,
        },
        settings::{
            AUTO_DEWARP_DEPTH_MAX, AUTO_DEWARP_DEPTH_MIN, Alignment, Binarization, CopyScope,
            Despeckle, Half, LayoutMode, MANUAL_SKEW_MAX_DEGREES, MANUAL_SKEW_MIN_DEGREES,
            MARGIN_MAX_MM, Margins, Options, OutputMode, PageLayout, PageOverride, PictureZone,
            PictureZoneLayer, ReadingOrder, Split, ZonePolygon,
        },
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    ui::{
        Badge, BadgeTone, BadgeVariant, CaretSide, Checkbox, CheckboxState, Disclosure, IconButton,
        NumberCommitted, NumberField, NumberFieldConfig, Popover, PopoverAlign, PopoverSide,
        SegmentOption, SegmentedControl, Select, SelectChanged, SelectOption, Slider,
        SliderChanged, SliderRange, SliderReleased, number_field, popover, select, slider, tokens,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, FontWeight, Hsla, Modifiers,
    MouseButton, Role, ScrollHandle, SharedString, Subscription, Window, div, font, prelude::*, px,
    relative, rgba, svg,
};
use serde_json::json;
use std::sync::Arc;

#[allow(dead_code)]
pub(super) const RAIL: f32 = 320.;
pub(super) const NARROW_SETTINGS_HEIGHT: f32 = 192.;
/// Manual deskew step size in degrees (`Act::PageSkew`, PR-S09).
pub(super) const SKEW_STEP_DEGREES: f64 = 0.5;
/// Keyboard step for auto-dewarp depth (`Act::DewarpDepth`, PR-S09).
pub(super) const DEWARP_DEPTH_STEP: f64 = 0.5;

const DESPECKLE_ORDER: [Despeckle; 4] = [
    Despeckle::Off,
    Despeckle::Cautious,
    Despeckle::Normal,
    Despeckle::Aggressive,
];

const THICKNESS_RANGE: SliderRange = SliderRange {
    min: -5.0,
    max: 5.0,
    step: 1.0,
};

const POINTS_PER_MM: f64 = 72.0 / 25.4;

/// Document-tab Output select choice combining the 4 raster modes with `"Original images"`
/// (`preserve_original_quality = true`), matching Stable's `documentOutputItems`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DocOutputChoice {
    Auto,
    Bw,
    Grayscale,
    Color,
    Original,
}

impl DocOutputChoice {
    const ALL: [Self; 5] = [
        Self::Auto,
        Self::Bw,
        Self::Grayscale,
        Self::Color,
        Self::Original,
    ];

    fn from_options(options: &Options) -> Option<Self> {
        if options.preserve_original_quality {
            Some(Self::Original)
        } else {
            match options.output_mode {
                OutputMode::Auto => Some(Self::Auto),
                OutputMode::Bw => Some(Self::Bw),
                OutputMode::Grayscale => Some(Self::Grayscale),
                OutputMode::Color => Some(Self::Color),
                OutputMode::Mixed => None,
            }
        }
    }

    fn output_mode(self) -> Option<OutputMode> {
        match self {
            Self::Auto => Some(OutputMode::Auto),
            Self::Bw => Some(OutputMode::Bw),
            Self::Grayscale => Some(OutputMode::Grayscale),
            Self::Color => Some(OutputMode::Color),
            Self::Original => None,
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Auto => output_key(OutputMode::Auto),
            Self::Bw => output_key(OutputMode::Bw),
            Self::Grayscale => output_key(OutputMode::Grayscale),
            Self::Color => output_key(OutputMode::Color),
            Self::Original => "scanCleanup.output.preserveOriginalQuality",
        }
    }
}

/// Settings-panel-private GPUI control entities owned by `controls.rs`.
pub(super) struct ScanControlsUi {
    scroll: ScrollHandle,
    // Document controls
    doc_output: Entity<Select<DocOutputChoice>>,
    doc_layout: Entity<Select<LayoutMode>>,
    doc_binarization: Entity<Select<Binarization>>,
    doc_despeckle: Entity<Select<Despeckle>>,
    doc_margin_linked: Entity<NumberField>,
    doc_margin_top: Entity<NumberField>,
    doc_margin_bottom: Entity<NumberField>,
    doc_margin_left: Entity<NumberField>,
    doc_margin_right: Entity<NumberField>,
    doc_dewarp_depth: Entity<NumberField>,
    thickness_slider: Entity<Slider>,
    thickness_subs: Vec<Subscription>,
    synced_thickness: i8,
    live_thickness: Option<i8>,
    output_info_popover: Entity<Popover>,
    doc_placement_popover: Entity<Popover>,
    reset_doc_popover: Entity<Popover>,

    // Page controls
    page_layout: Entity<Select<PageLayout>>,
    page_output: Entity<Select<Option<OutputMode>>>,
    page_skew: Entity<NumberField>,
    page_margin_linked: Entity<NumberField>,
    page_margin_top: Entity<NumberField>,
    page_margin_bottom: Entity<NumberField>,
    page_margin_left: Entity<NumberField>,
    page_margin_right: Entity<NumberField>,
    page_placement_popover: Entity<Popover>,
    apply_scope_popover: Entity<Popover>,

    // Sync snapshots to avoid redundant edits or clobbering active typing
    synced_language: usize,
    synced_doc_output: Option<DocOutputChoice>,
    synced_doc_output_mode: OutputMode,
    synced_doc_layout: LayoutMode,
    synced_doc_binarization: Binarization,
    synced_doc_despeckle: Despeckle,
    synced_doc_margins: Margins,
    synced_doc_dewarp_depth: Option<f64>,
    synced_page_key: (u32, EditScope, Vec<u32>),
    synced_page_layout: Option<PageLayout>,
    synced_page_output: Option<Option<OutputMode>>,
    synced_page_inherited_output: Option<OutputMode>,
    synced_page_skew: Option<f64>,
    synced_page_margin_linked: Option<f64>,
    synced_page_margin_sides: [Option<f64>; 4],
    _subscriptions: Vec<Subscription>,
}

/// Cloned entity handles used while rendering `scan_rail` so `self` stays unborrowed.
#[derive(Clone)]
struct ControlsHandles {
    scroll: ScrollHandle,
    doc_output: Entity<Select<DocOutputChoice>>,
    doc_layout: Entity<Select<LayoutMode>>,
    doc_binarization: Entity<Select<Binarization>>,
    doc_despeckle: Entity<Select<Despeckle>>,
    doc_margin_linked: Entity<NumberField>,
    doc_margin_top: Entity<NumberField>,
    doc_margin_bottom: Entity<NumberField>,
    doc_margin_left: Entity<NumberField>,
    doc_margin_right: Entity<NumberField>,
    doc_dewarp_depth: Entity<NumberField>,
    thickness_slider: Entity<Slider>,
    live_thickness: Option<i8>,
    output_info_popover: Entity<Popover>,
    doc_placement_popover: Entity<Popover>,
    reset_doc_popover: Entity<Popover>,
    page_layout: Entity<Select<PageLayout>>,
    page_output: Entity<Select<Option<OutputMode>>>,
    page_skew: Entity<NumberField>,
    page_margin_linked: Entity<NumberField>,
    page_margin_top: Entity<NumberField>,
    page_margin_bottom: Entity<NumberField>,
    page_margin_left: Entity<NumberField>,
    page_margin_right: Entity<NumberField>,
    page_placement_popover: Entity<Popover>,
    apply_scope_popover: Entity<Popover>,
}

impl ScanControlsUi {
    fn handles(&self) -> ControlsHandles {
        ControlsHandles {
            scroll: self.scroll.clone(),
            doc_output: self.doc_output.clone(),
            doc_layout: self.doc_layout.clone(),
            doc_binarization: self.doc_binarization.clone(),
            doc_despeckle: self.doc_despeckle.clone(),
            doc_margin_linked: self.doc_margin_linked.clone(),
            doc_margin_top: self.doc_margin_top.clone(),
            doc_margin_bottom: self.doc_margin_bottom.clone(),
            doc_margin_left: self.doc_margin_left.clone(),
            doc_margin_right: self.doc_margin_right.clone(),
            doc_dewarp_depth: self.doc_dewarp_depth.clone(),
            thickness_slider: self.thickness_slider.clone(),
            live_thickness: self.live_thickness,
            output_info_popover: self.output_info_popover.clone(),
            doc_placement_popover: self.doc_placement_popover.clone(),
            reset_doc_popover: self.reset_doc_popover.clone(),
            page_layout: self.page_layout.clone(),
            page_output: self.page_output.clone(),
            page_skew: self.page_skew.clone(),
            page_margin_linked: self.page_margin_linked.clone(),
            page_margin_top: self.page_margin_top.clone(),
            page_margin_bottom: self.page_margin_bottom.clone(),
            page_margin_left: self.page_margin_left.clone(),
            page_margin_right: self.page_margin_right.clone(),
            page_placement_popover: self.page_placement_popover.clone(),
            apply_scope_popover: self.apply_scope_popover.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ScopeValue<T> {
    Empty,
    Uniform(T),
    Mixed,
}

pub(super) fn resolve_mixed<T: PartialEq>(values: impl IntoIterator<Item = T>) -> ScopeValue<T> {
    let mut iter = values.into_iter();
    let Some(first) = iter.next() else {
        return ScopeValue::Empty;
    };
    if iter.all(|v| v == first) {
        ScopeValue::Uniform(first)
    } else {
        ScopeValue::Mixed
    }
}

pub(super) fn round_tenth(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

pub(super) fn step_dewarp_depth(current: Option<f64>, delta: i32) -> f64 {
    let base = current.unwrap_or(1.0);
    round_tenth(
        (base + f64::from(delta) * DEWARP_DEPTH_STEP)
            .clamp(AUTO_DEWARP_DEPTH_MIN, AUTO_DEWARP_DEPTH_MAX),
    )
}

pub(super) fn step_manual_skew(current: Option<f64>, delta: i32) -> f64 {
    round_tenth(
        (current.unwrap_or(0.0) + f64::from(delta) * SKEW_STEP_DEGREES)
            .clamp(MANUAL_SKEW_MIN_DEGREES, MANUAL_SKEW_MAX_DEGREES),
    )
}

pub(super) fn output_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoDescription",
        OutputMode::Bw => "scanCleanup.output.bw",
        OutputMode::Mixed => "scanCleanup.output.mixed",
        OutputMode::Grayscale => "scanCleanup.output.grayscale",
        OutputMode::Color => "scanCleanup.output.color",
    }
}

fn output_description_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.description.auto",
        OutputMode::Bw => "scanCleanup.output.description.bw",
        OutputMode::Mixed => "scanCleanup.output.description.mixed",
        OutputMode::Grayscale => "scanCleanup.output.description.grayscale",
        OutputMode::Color => "scanCleanup.output.description.color",
    }
}

pub(super) fn short_mode_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoShort",
        OutputMode::Bw => "scanCleanup.output.bwShort",
        OutputMode::Mixed => "scanCleanup.output.mixedShort",
        OutputMode::Grayscale => "scanCleanup.output.grayscaleShort",
        OutputMode::Color => "scanCleanup.output.colorShort",
    }
}

pub(super) fn binarization_key(method: Binarization) -> &'static str {
    match method {
        Binarization::Auto => "scanCleanup.advanced.binarization.auto",
        Binarization::Otsu => "scanCleanup.advanced.binarization.otsu",
        Binarization::Sauvola => "scanCleanup.advanced.binarization.sauvola",
        Binarization::Wolf => "scanCleanup.advanced.binarization.wolf",
    }
}

pub(super) fn layout_key(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Auto => "scanCleanup.layout.auto",
        LayoutMode::ForceSingle => "scanCleanup.layout.single",
        LayoutMode::ForceTwoPage => "scanCleanup.layout.twoPage",
    }
}

pub(super) fn alignment_key(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Ink => "scanCleanup.pageSize.ink",
        Alignment::TopLeft => "scanCleanup.pageSize.topLeft",
        Alignment::TopCenter => "scanCleanup.pageSize.topCenter",
        Alignment::TopRight => "scanCleanup.pageSize.topRight",
        Alignment::CenterLeft => "scanCleanup.pageSize.centerLeft",
        Alignment::Center => "scanCleanup.pageSize.center",
        Alignment::CenterRight => "scanCleanup.pageSize.centerRight",
        Alignment::BottomLeft => "scanCleanup.pageSize.bottomLeft",
        Alignment::BottomCenter => "scanCleanup.pageSize.bottomCenter",
        Alignment::BottomRight => "scanCleanup.pageSize.bottomRight",
    }
}

fn alignment_icon(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Ink => "ph:text-align-center",
        Alignment::TopLeft => "ph:arrow-up-left",
        Alignment::TopCenter => "ph:arrow-up",
        Alignment::TopRight => "ph:arrow-up-right",
        Alignment::CenterLeft => "ph:arrow-left",
        Alignment::Center => "ph:dot-outline",
        Alignment::CenterRight => "ph:arrow-right",
        Alignment::BottomLeft => "ph:arrow-down-left",
        Alignment::BottomCenter => "ph:arrow-down",
        Alignment::BottomRight => "ph:arrow-down-right",
    }
}

pub(super) fn despeckle_key(level: Despeckle) -> &'static str {
    match level {
        Despeckle::Off => "scanCleanup.advanced.despeckle.off",
        Despeckle::Cautious => "scanCleanup.advanced.despeckle.cautious",
        Despeckle::Normal => "scanCleanup.advanced.despeckle.normal",
        Despeckle::Aggressive => "scanCleanup.advanced.despeckle.aggressive",
    }
}

pub(super) fn copy_scope_key(scope: CopyScope) -> &'static str {
    match scope {
        CopyScope::All => "scanCleanup.settings.applyScopes.allPages",
        CopyScope::Selected => "scanCleanup.settings.applyScopes.selectedPages",
        CopyScope::FromHere => "scanCleanup.settings.applyScopes.fromHere",
        CopyScope::EveryOther => "scanCleanup.settings.applyScopes.everyOther",
    }
}

pub(super) fn page_layout_key(layout: PageLayout) -> &'static str {
    match layout {
        PageLayout::Auto => "scanCleanup.pages.override.auto",
        PageLayout::Single => "scanCleanup.pages.override.single",
        PageLayout::Spread => "scanCleanup.pages.override.spread",
        PageLayout::KeepLeft => "scanCleanup.pages.override.keepLeft",
        PageLayout::KeepRight => "scanCleanup.pages.override.keepRight",
    }
}

pub(super) fn half_key(half: Half) -> &'static str {
    match half {
        Half::Full => "scanCleanup.preview.outputHalf.full",
        Half::Left => "scanCleanup.preview.outputHalf.left",
        Half::Right => "scanCleanup.preview.outputHalf.right",
    }
}

fn mode_reason_key(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "blank" => "scanCleanup.pages.diagnostics.modeReason.blank",
        "color-chroma" => "scanCleanup.pages.diagnostics.modeReason.color-chroma",
        "text-with-pictures" => "scanCleanup.pages.diagnostics.modeReason.text-with-pictures",
        "continuous-tone" => "scanCleanup.pages.diagnostics.modeReason.continuous-tone",
        "bimodal-text" => "scanCleanup.pages.diagnostics.modeReason.bimodal-text",
        "uncertain-tonal" => "scanCleanup.pages.diagnostics.modeReason.uncertain-tonal",
        _ => return None,
    })
}

fn margins_uniform(m: Margins) -> Option<f64> {
    if (m.top_mm - m.right_mm).abs() < 1e-6
        && (m.top_mm - m.bottom_mm).abs() < 1e-6
        && (m.top_mm - m.left_mm).abs() < 1e-6
    {
        Some(m.top_mm)
    } else {
        None
    }
}

fn margin_side(m: Margins, side: Side) -> f64 {
    match side {
        Side::Top => m.top_mm,
        Side::Bottom => m.bottom_mm,
        Side::Left => m.left_mm,
        Side::Right => m.right_mm,
    }
}

fn set_margin_side(m: &mut Margins, side: Side, value: f64) {
    match side {
        Side::Top => m.top_mm = value,
        Side::Bottom => m.bottom_mm = value,
        Side::Left => m.left_mm = value,
        Side::Right => m.right_mm = value,
    }
}

fn format_thickness(thickness: i8) -> String {
    if thickness > 0 {
        format!("+{thickness}")
    } else {
        thickness.to_string()
    }
}

/// The value after `current` in `all`, `delta` steps on, wrapping.
pub(super) fn cycle<T: Copy + PartialEq>(all: &[T], current: T, delta: i32) -> T {
    let index = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    let len = all.len() as i32;
    all[(index + delta).rem_euclid(len) as usize]
}

fn doc_output_options(strings: &Strings) -> Vec<SelectOption<DocOutputChoice>> {
    DocOutputChoice::ALL
        .iter()
        .copied()
        .map(|choice| SelectOption::new(choice, strings.text(choice.label_key()).to_owned()))
        .collect()
}

struct MatchedSizeDriverView {
    prefix: String,
    page: u32,
    page_label: String,
}

struct MatchedSizeSummaryView {
    dimensions_text: Option<String>,
    drivers: Vec<MatchedSizeDriverView>,
}

fn points_to_rounded_mm(points: f64) -> i64 {
    (points / POINTS_PER_MM).round() as i64
}

fn format_matched_size_driver_page(page: u32, half: Half, strings: &Strings) -> String {
    match half {
        Half::Left => fill(
            strings.text("scanCleanup.pageSize.driverPageHalf"),
            &[
                ("page", page.to_string()),
                (
                    "half",
                    strings.text("scanCleanup.pageSize.halfLeft").to_owned(),
                ),
            ],
        ),
        Half::Right => fill(
            strings.text("scanCleanup.pageSize.driverPageHalf"),
            &[
                ("page", page.to_string()),
                (
                    "half",
                    strings.text("scanCleanup.pageSize.halfRight").to_owned(),
                ),
            ],
        ),
        Half::Full => fill(
            strings.text("scanCleanup.pageSize.driverPage"),
            &[("page", page.to_string())],
        ),
    }
}

fn matched_size_summary_from_review(
    review: &MatchedSizeReview,
    strings: &Strings,
) -> Option<MatchedSizeSummaryView> {
    if !review.settled {
        return None;
    }
    const TYPICAL_DELTA_RATIO: f64 = 1.05;
    let entry_w = review.entries.iter().find(|entry| {
        entry.role == SizeReviewRole::SetsSize
            && matches!(entry.axes, SizeReviewAxes::Width | SizeReviewAxes::Both)
    });
    let entry_h = review.entries.iter().find(|entry| {
        entry.role == SizeReviewRole::SetsSize
            && matches!(entry.axes, SizeReviewAxes::Height | SizeReviewAxes::Both)
    });
    let target_w = review
        .target_width_points
        .or_else(|| entry_w.map(|e| e.width_points).filter(|&w| w > 0.0));
    let target_h = review
        .target_height_points
        .or_else(|| entry_h.map(|e| e.height_points).filter(|&h| h > 0.0));
    let width_driver = review.width_driver.or_else(|| {
        entry_w.map(|e| crate::scan::job::MatchedSizeDriver {
            page: e.page,
            half: e.half,
        })
    });
    let height_driver = review.height_driver.or_else(|| {
        entry_h.map(|e| crate::scan::job::MatchedSizeDriver {
            page: e.page,
            half: e.half,
        })
    });
    if target_w.is_none() && target_h.is_none() && width_driver.is_none() && height_driver.is_none()
    {
        return None;
    }

    let dimensions_text = match (target_w, target_h) {
        (Some(tw), Some(th)) => {
            let width_mm = points_to_rounded_mm(tw);
            let height_mm = points_to_rounded_mm(th);
            let show_typical = match (
                review.reference_width_points,
                review.reference_height_points,
            ) {
                (Some(rw), Some(rh)) => {
                    let ref_w = points_to_rounded_mm(rw);
                    let ref_h = points_to_rounded_mm(rh);
                    (tw >= rw * TYPICAL_DELTA_RATIO || th >= rh * TYPICAL_DELTA_RATIO)
                        && (width_mm != ref_w || height_mm != ref_h)
                }
                _ => false,
            };
            if show_typical {
                let ref_w = points_to_rounded_mm(review.reference_width_points.unwrap_or(tw));
                let ref_h = points_to_rounded_mm(review.reference_height_points.unwrap_or(th));
                Some(fill(
                    strings.text("scanCleanup.pageSize.dimensionsWithTypical"),
                    &[
                        ("width", width_mm.to_string()),
                        ("height", height_mm.to_string()),
                        ("refWidth", ref_w.to_string()),
                        ("refHeight", ref_h.to_string()),
                    ],
                ))
            } else {
                Some(fill(
                    strings.text("scanCleanup.pageSize.dimensions"),
                    &[
                        ("width", width_mm.to_string()),
                        ("height", height_mm.to_string()),
                    ],
                ))
            }
        }
        _ => None,
    };

    let mut drivers = Vec::new();
    match (width_driver, height_driver) {
        (Some(w), Some(h)) if w.page == h.page && w.half == h.half => {
            drivers.push(MatchedSizeDriverView {
                prefix: strings.text("scanCleanup.pageSize.driverSame").to_owned(),
                page: w.page,
                page_label: format_matched_size_driver_page(w.page, w.half, strings),
            });
        }
        _ => {
            if let Some(w) = width_driver {
                drivers.push(MatchedSizeDriverView {
                    prefix: strings.text("scanCleanup.pageSize.driverWidest").to_owned(),
                    page: w.page,
                    page_label: format_matched_size_driver_page(w.page, w.half, strings),
                });
            }
            if let Some(h) = height_driver {
                drivers.push(MatchedSizeDriverView {
                    prefix: strings
                        .text("scanCleanup.pageSize.driverTallest")
                        .to_owned(),
                    page: h.page,
                    page_label: format_matched_size_driver_page(h.page, h.half, strings),
                });
            }
        }
    }

    Some(MatchedSizeSummaryView {
        dimensions_text,
        drivers,
    })
}

fn doc_layout_options(strings: &Strings) -> Vec<SelectOption<LayoutMode>> {
    LayoutMode::ALL
        .iter()
        .copied()
        .map(|mode| SelectOption::new(mode, strings.text(layout_key(mode)).to_owned()))
        .collect()
}

fn doc_binarization_options(strings: &Strings) -> Vec<SelectOption<Binarization>> {
    Binarization::ALL
        .iter()
        .copied()
        .map(|method| SelectOption::new(method, strings.text(binarization_key(method)).to_owned()))
        .collect()
}

fn doc_despeckle_options(strings: &Strings) -> Vec<SelectOption<Despeckle>> {
    DESPECKLE_ORDER
        .iter()
        .copied()
        .map(|level| SelectOption::new(level, strings.text(despeckle_key(level)).to_owned()))
        .collect()
}

fn page_layout_options(strings: &Strings) -> Vec<SelectOption<PageLayout>> {
    PageLayout::ALL
        .iter()
        .copied()
        .map(|layout| SelectOption::new(layout, strings.text(page_layout_key(layout)).to_owned()))
        .collect()
}

fn page_output_options(
    inherited_mode: Option<OutputMode>,
    strings: &Strings,
) -> Vec<SelectOption<Option<OutputMode>>> {
    let follow_label = match inherited_mode {
        Some(mode) if mode != OutputMode::Auto => fill(
            strings.text("scanCleanup.pages.outputModeFollowDocumentWithMode"),
            &[("mode", strings.text(output_key(mode)).to_owned())],
        ),
        _ => strings
            .text("scanCleanup.pages.outputModeFollowDocument")
            .to_owned(),
    };
    let mut items = vec![SelectOption::new(None, follow_label)];
    for &mode in &OutputMode::ALL[1..] {
        items.push(SelectOption::new(
            Some(mode),
            strings.text(output_key(mode)).to_owned(),
        ));
    }
    items
}

fn margin_field_config() -> NumberFieldConfig {
    NumberFieldConfig::range(0.0, MARGIN_MAX_MM, 1.0)
        .precision(0)
        .allow_empty(true)
}

fn dewarp_field_config() -> NumberFieldConfig {
    NumberFieldConfig::range(
        AUTO_DEWARP_DEPTH_MIN,
        AUTO_DEWARP_DEPTH_MAX,
        DEWARP_DEPTH_STEP,
    )
    .precision(1)
    .allow_empty(true)
}

fn skew_field_config() -> NumberFieldConfig {
    NumberFieldConfig::range(
        MANUAL_SKEW_MIN_DEGREES,
        MANUAL_SKEW_MAX_DEGREES,
        SKEW_STEP_DEGREES,
    )
    .precision(1)
    .allow_empty(true)
}

#[derive(Clone, Debug, PartialEq)]
enum AutoValueState {
    Auto,
    Mixed,
    Manual(String),
}

type ClickCallback = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type AlignmentCallback = Arc<dyn Fn(Alignment, &mut Window, &mut App)>;

/// Renders Stable's `ScanCleanupSettingLabel`:
/// `[label] [reserved 6px dot slot] [flex-1] [optional mixed] [reserved 20px reset IconButton slot]`
/// so toggling an override dot or reset button never shifts layout.
#[allow(clippy::too_many_arguments)]
fn setting_label(
    id_prefix: &'static str,
    label: String,
    as_heading: bool,
    overridden: bool,
    mixed: bool,
    can_override: bool,
    on_reset: Option<ClickCallback>,
    strings: &Strings,
    theme: &Theme,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    let mut left = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w_0()
        .gap(s(tokens::SPACE_SM))
        .child(
            div()
                .min_w_0()
                .whitespace_normal()
                .text_size(s(if as_heading {
                    tokens::TEXT_SIZE_BODY_SM
                } else {
                    tokens::TEXT_SIZE_SECONDARY
                }))
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(if as_heading {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if as_heading { theme.strong } else { theme.text })
                .child(label),
        );

    if can_override {
        left = left.child(
            div()
                .size(s(6.0))
                .flex_none()
                .rounded_full()
                .when(overridden, |dot| dot.bg(theme.primary)),
        );
    }

    let mut row = div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .min_w_0()
        .min_h(s(20.0))
        .gap(s(tokens::SPACE_SM))
        .child(left);

    if mixed || can_override {
        let mut right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(tokens::SPACE_SM));
        if mixed {
            right = right.child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.dimmed)
                    .whitespace_nowrap()
                    .child(strings.text("scanCleanup.settings.mixed").to_owned()),
            );
        }
        if can_override {
            if overridden && let Some(handler) = on_reset {
                let reset_label = strings
                    .text("scanCleanup.settings.resetToDocument")
                    .to_owned();
                right = right.child(
                    IconButton::new(
                        SharedString::from(format!("{id_prefix}-reset")),
                        "ph:arrow-counter-clockwise",
                        reset_label,
                    )
                    .size(s(20.0))
                    .icon_size(s(12.0))
                    .on_click(move |event, window, cx| handler(event, window, cx)),
                );
            } else {
                right = right.child(div().size(s(20.0)).flex_none());
            }
        }
        row = row.child(right);
    }

    row.into_any_element()
}

/// Renders Stable's `ScanCleanupAutoValueRow`: label, optional entry widget, and a fixed-height
/// Automatic / Mixed / Manual pill with inline clear button so state changes never shift height.
#[allow(clippy::too_many_arguments)]
fn auto_value_row(
    id_prefix: &'static str,
    label: String,
    state: AutoValueState,
    entry: Option<AnyElement>,
    on_reset: ClickCallback,
    strings: &Strings,
    theme: &Theme,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    let pill: AnyElement = match state {
        AutoValueState::Auto => div()
            .flex()
            .flex_none()
            .items_center()
            .h(s(tokens::SCAN_SETTINGS_AFFORDANCE_HEIGHT))
            .text_size(s(tokens::TEXT_SIZE_CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.dimmed)
            .whitespace_nowrap()
            .child(strings.text("scanCleanup.settings.automatic").to_owned())
            .into_any_element(),
        AutoValueState::Mixed => {
            let mixed = strings
                .text("scanCleanup.settings.mixed")
                .trim_start_matches('—')
                .trim()
                .to_owned();
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(s(tokens::SCAN_SETTINGS_AFFORDANCE_HEIGHT))
                .px(s(tokens::SPACE_3XL))
                .rounded_full()
                .bg(theme.elevated)
                .text_size(s(tokens::TEXT_SIZE_CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted)
                .whitespace_nowrap()
                .child(mixed)
                .into_any_element()
        }
        AutoValueState::Manual(text_val) => {
            let clear_label = strings
                .text("scanCleanup.settings.returnToAutomatic")
                .to_owned();
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(s(tokens::SCAN_SETTINGS_AFFORDANCE_HEIGHT))
                .pl(s(tokens::SPACE_3XL))
                .pr(s(tokens::SPACE_SM))
                .gap(s(tokens::SPACE_XS))
                .rounded_full()
                .bg(theme.accent_soft)
                .text_color(theme.primary)
                .child(
                    div()
                        .font(font(tokens::FONT_MONO[0]))
                        .text_size(s(tokens::TEXT_SIZE_CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(text_val),
                )
                .child(
                    IconButton::new(
                        SharedString::from(format!("{id_prefix}-clear")),
                        "ph:x",
                        clear_label,
                    )
                    .size(s(18.0))
                    .icon_size(s(11.0))
                    .icon_color(theme.primary)
                    .on_click(move |event, window, cx| on_reset(event, window, cx)),
                )
                .into_any_element()
        }
    };

    if let Some(entry_el) = entry {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_MD))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                    .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(s(tokens::SPACE_3XL))
                    .child(
                        div()
                            .flex_none()
                            .w(s(tokens::CONTROL_HEIGHT_SM * 5.0))
                            .max_w_full()
                            .child(entry_el),
                    )
                    .child(pill),
            )
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .min_h(s(tokens::SCAN_SETTINGS_AFFORDANCE_HEIGHT))
            .gap(s(tokens::SPACE_SM))
            .child(
                div()
                    .min_w_0()
                    .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                    .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(label),
            )
            .child(pill)
            .into_any_element()
    }
}

/// Renders a placement trigger button + 3×3 anchor grid + `Ink` button inside a `ui::Popover`.
#[allow(clippy::too_many_arguments)]
fn placement_picker(
    pop: &Entity<Popover>,
    id_prefix: &'static str,
    label: String,
    selected: Option<Alignment>,
    mixed: bool,
    disabled: bool,
    on_choose: AlignmentCallback,
    strings: &Strings,
    theme: &Theme,
    dark: bool,
    scale: f32,
    cx: &App,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    let primary_fg: Hsla = rgba(palette.primary_fg).into();
    let hover_bg = theme.elevated;
    let is_open = pop.read(cx).is_open();

    let trigger_text = if mixed {
        strings.text("scanCleanup.settings.mixed").to_owned()
    } else if let Some(alignment) = selected {
        strings.text(alignment_key(alignment)).to_owned()
    } else {
        strings
            .text("scanCleanup.pages.outputModeFollowDocument")
            .to_owned()
    };

    let pop_toggle = pop.clone();
    let trigger = div()
        .id(SharedString::from(format!("{id_prefix}-trigger")))
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{label}: {trigger_text}")))
        .aria_expanded(is_open)
        .flex()
        .items_center()
        .w_full()
        .h(s(tokens::CONTROL_HEIGHT_SM))
        .px(s(tokens::SPACE_6XL))
        .gap(s(tokens::SPACE_3XL))
        .rounded(s(tokens::CONTROL_RADIUS))
        .bg(theme.chrome)
        .border_1()
        .border_color(if is_open {
            theme.primary
        } else {
            theme.strong_border
        })
        .when(disabled, |el| el.opacity(tokens::OPACITY_DISABLED))
        .when(!disabled, |el| {
            el.keyboard_control(*theme)
                .cursor_pointer()
                .hover(move |st| st.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| {
                    pop_toggle.update(cx, |p, cx| p.toggle(window, cx));
                })
        })
        .when_some(selected, |el, alignment| {
            el.child(
                svg()
                    .path(alignment_icon(alignment))
                    .size(s(tokens::CONTROL_ICON_SM))
                    .flex_none()
                    .text_color(theme.dimmed),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                .text_color(if mixed { theme.dimmed } else { theme.strong })
                .child(trigger_text),
        )
        .child(
            svg()
                .path("ph:caret-down")
                .size(s(tokens::CONTROL_ICON_SM))
                .flex_none()
                .text_color(theme.dimmed),
        );

    let ink_selected = !mixed && selected == Some(Alignment::Ink);
    let pop_ink = pop.clone();
    let choose_ink = on_choose.clone();
    let ink_btn = div()
        .id(SharedString::from(format!("{id_prefix}-ink")))
        .role(Role::RadioButton)
        .aria_label(SharedString::from(
            strings.text(alignment_key(Alignment::Ink)).to_owned(),
        ))
        .aria_selected(ink_selected)
        .flex()
        .items_center()
        .w_full()
        .h(s(tokens::CONTROL_HEIGHT_SM))
        .px(s(tokens::SPACE_3XL))
        .gap(s(tokens::SPACE_3XL))
        .rounded(s(tokens::CONTROL_RADIUS))
        .border_1()
        .border_color(if ink_selected {
            theme.primary
        } else {
            gpui::transparent_black()
        })
        .bg(if ink_selected {
            theme.accent_soft
        } else {
            gpui::transparent_black()
        })
        .text_color(if ink_selected {
            theme.primary
        } else {
            theme.text
        })
        .keyboard_control(*theme)
        .cursor_pointer()
        .hover(move |st| st.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |_, window, cx| {
            choose_ink(Alignment::Ink, window, cx);
            pop_ink.update(cx, |p, cx| p.close(true, window, cx));
        })
        .child(
            svg()
                .path(alignment_icon(Alignment::Ink))
                .size(s(tokens::CONTROL_ICON_SM))
                .flex_none()
                .text_color(if ink_selected {
                    theme.primary
                } else {
                    theme.text
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                .font_weight(if ink_selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .child(strings.text(alignment_key(Alignment::Ink)).to_owned()),
        )
        .when(ink_selected, |el| {
            el.child(
                svg()
                    .path("ph:check")
                    .size(s(tokens::ICON_SIZE_XS))
                    .flex_none()
                    .text_color(theme.primary),
            )
        });

    let mut grid = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(s(tokens::SPACE_SM))
        .p(s(tokens::SPACE_3XL))
        .rounded(s(tokens::RADIUS_MD))
        .border_1()
        .border_color(theme.border)
        .bg(theme.elevated);

    for row_idx in 0..3 {
        let mut row_el = div().flex().items_center().gap(s(tokens::SPACE_SM));
        for col_idx in 0..3 {
            let alignment = FIXED_ALIGNMENTS[row_idx * 3 + col_idx];
            let is_selected = !mixed && selected == Some(alignment);
            let pop_cell = pop.clone();
            let choose_cell = on_choose.clone();
            let cell_label = strings.text(alignment_key(alignment)).to_owned();
            let mut btn = IconButton::new(
                SharedString::from(format!("{id_prefix}-anchor-{row_idx}-{col_idx}")),
                alignment_icon(alignment),
                cell_label,
            )
            .role(Role::RadioButton)
            .size(s(32.0))
            .icon_size(s(tokens::CONTROL_ICON_SM))
            .selected(is_selected)
            .on_click(move |_, window, cx| {
                choose_cell(alignment, window, cx);
                pop_cell.update(cx, |p, cx| p.close(true, window, cx));
            });
            if is_selected {
                btn = btn
                    .bg(theme.primary)
                    .icon_color(primary_fg)
                    .hover_bg(theme.primary)
                    .hover_fg(primary_fg);
            }
            row_el = row_el.child(btn);
        }
        grid = grid.child(row_el);
    }

    let caption = selected
        .filter(|&a| !mixed && a != Alignment::Ink)
        .map(|a| strings.text(alignment_key(a)).to_owned())
        .unwrap_or_else(|| {
            strings
                .text("scanCleanup.settings.contentPlacementFixedHint")
                .to_owned()
        });

    let content = div()
        .flex()
        .flex_col()
        .w(s(196.0))
        .p(s(tokens::SPACE_6XL))
        .gap(s(tokens::SPACE_3XL))
        .child(ink_btn)
        .child(grid)
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(s(tokens::TEXT_SIZE_CAPTION))
                .text_color(theme.muted)
                .child(caption),
        );

    popover(
        pop,
        SharedString::from(format!("{id_prefix}-popover")),
        label,
        trigger,
        content,
        cx,
    )
    .side(PopoverSide::Bottom)
    .align(PopoverAlign::End)
    .disabled(disabled)
    .into_any_element()
}

/// Renders a standard secondary/outline or soft/ghost full-width panel action button.
#[allow(clippy::too_many_arguments)]
fn panel_action_button(
    id: impl Into<ElementId>,
    debug_id: Option<&'static str>,
    label: String,
    leading_icon: Option<&'static str>,
    trailing_icon: Option<&'static str>,
    bg: Hsla,
    hover_bg: Hsla,
    fg: Hsla,
    border: Hsla,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    theme: &Theme,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    let mut el = div()
        .id(id)
        .when_some(debug_id, |d, selector| {
            d.debug_selector(move || selector.to_owned())
        })
        .role(Role::Button)
        .aria_label(SharedString::from(label.clone()))
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .min_h(s(tokens::CONTROL_HEIGHT_SM))
        .px(s(tokens::SPACE_6XL))
        .py(s(tokens::SPACE_SM))
        .gap(s(tokens::SPACE_SM))
        .rounded(s(tokens::CONTROL_RADIUS))
        .when(border != gpui::transparent_black(), |el| {
            el.border_1().border_color(border)
        })
        .bg(bg)
        .text_color(fg)
        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
        .font_weight(FontWeight::MEDIUM)
        .when(disabled, |d| {
            d.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!disabled, |d| {
            d.keyboard_control(*theme)
                .cursor_pointer()
                .hover(move |st| st.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(on_click)
        });

    if let Some(icon) = leading_icon {
        el = el.child(
            svg()
                .path(icon)
                .size(s(tokens::CONTROL_ICON_SM))
                .flex_none()
                .text_color(fg),
        );
    }
    el = el.child(
        div()
            .min_w_0()
            .whitespace_normal()
            .text_center()
            .child(label),
    );
    if let Some(icon) = trailing_icon {
        el = el.child(
            svg()
                .path(icon)
                .size(s(tokens::ICON_SIZE_XS))
                .flex_none()
                .text_color(fg),
        );
    }
    el.into_any_element()
}

fn show_reading_order(options: &Options, pages: &[PageRecord], total: u32) -> bool {
    let defaults = &options.page_override_defaults;
    options.layout_mode == LayoutMode::ForceTwoPage
        || defaults.layout_override == PageLayout::Spread
        || defaults.manual_split.is_some()
        || options
            .page_overrides
            .values()
            .any(|page| page.layout_override == PageLayout::Spread || page.manual_split.is_some())
        || pages.iter().any(|page| page.layout == Layout::Spread)
        || (options.layout_mode == LayoutMode::Auto
            && pages.len() < total as usize
            && (defaults.layout_override == PageLayout::Auto
                || options.page_overrides.iter().any(|(&number, page)| {
                    number as usize > pages.len()
                        && number <= total
                        && page.layout_override == PageLayout::Auto
                })))
}

struct DiagnosticGroup {
    heading: &'static str,
    rows: Vec<(&'static str, String)>,
}

fn diagnostic_groups(
    record: &PageRecord,
    strings: &Strings,
) -> impl Iterator<Item = DiagnosticGroup> {
    let layout = strings.text(match record.layout {
        Layout::Single => "scanCleanup.pages.classification.single",
        Layout::Spread => "scanCleanup.pages.classification.spread",
        Layout::Offcut => "scanCleanup.pages.classification.offcut",
    });
    let mode = record.recommended.map(|mode| {
        (
            "scanCleanup.pages.diagnostics.recommendedMode",
            strings.text(output_key(mode)).to_owned(),
        )
    });
    let reason = record
        .reason
        .as_deref()
        .and_then(mode_reason_key)
        .map(|key| {
            (
                "scanCleanup.pages.diagnostics.reason",
                strings.text(key).to_owned(),
            )
        });

    // Detection records expose no content-trim diagnostics.
    [
        DiagnosticGroup {
            heading: "scanCleanup.pages.diagnostics.modeDecision",
            rows: mode.into_iter().chain(reason).collect(),
        },
        DiagnosticGroup {
            heading: "scanCleanup.pages.diagnostics.geometry",
            rows: vec![(
                "scanCleanup.pages.diagnostics.layout",
                fill(
                    strings.text("scanCleanup.pages.diagnostics.layoutValue"),
                    &[
                        ("layout", layout.to_owned()),
                        (
                            "confidence",
                            format!("{:.0}%", (record.confidence * 100.0).round()),
                        ),
                    ],
                ),
            )],
        },
    ]
    .into_iter()
    .filter(|group| !group.rows.is_empty())
}

impl Viewer {
    fn subscribe_thickness_slider(
        slider_entity: &Entity<Slider>,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let on_change = cx.subscribe(
            slider_entity,
            |viewer, _, SliderChanged(val): &SliderChanged, cx| {
                let next = val.round().clamp(-5.0, 5.0) as i8;
                if let Some(ui) = viewer.scan.controls_ui.as_mut()
                    && ui.live_thickness != Some(next)
                {
                    ui.live_thickness = Some(next);
                    cx.notify();
                }
            },
        );
        let on_release = cx.subscribe(
            slider_entity,
            |viewer, _, SliderReleased(val): &SliderReleased, cx| {
                let next = val.round().clamp(-5.0, 5.0) as i8;
                if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                    ui.live_thickness = None;
                    ui.synced_thickness = next;
                }
                if viewer.scan_options(cx).thickness != next {
                    viewer.scan_edit(|o| o.thickness = next, cx);
                } else {
                    cx.notify();
                }
            },
        );
        vec![on_change, on_release]
    }

    fn ensure_scan_controls_ui(&mut self, cx: &mut Context<Self>) -> ControlsHandles {
        let options = self.scan_options(cx);
        let strings = cx.global::<Settings>().active.strings.clone();
        let lang = strings.language;
        let selected_pages = self.scan_selected_pages();
        let scope_overrides = self.scan_scope_overrides(&options);
        let page_key = (self.scan.page, self.scan.scope, selected_pages);

        let page_layout_val = match resolve_mixed(scope_overrides.iter().map(|p| p.layout_override))
        {
            ScopeValue::Uniform(v) => Some(v),
            ScopeValue::Mixed | ScopeValue::Empty => None,
        };
        let page_output_val =
            match resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override)) {
                ScopeValue::Uniform(v) => Some(v),
                ScopeValue::Mixed | ScopeValue::Empty => None,
            };
        let page_inherited_output = if page_key.2.len() >= 2 {
            (options.output_mode != OutputMode::Auto).then_some(options.output_mode)
        } else if options.output_mode != OutputMode::Auto {
            Some(options.output_mode)
        } else {
            self.shared().and_then(|shared| {
                let doc = shared.read(cx);
                doc.scan
                    .current(doc.generation)
                    .and_then(|r| r.page(self.scan.page))
                    .and_then(|rec| rec.recommended)
            })
        };
        let page_skew_val =
            match resolve_mixed(scope_overrides.iter().map(|p| p.manual_skew_degrees)) {
                ScopeValue::Uniform(Some(v)) => Some(v),
                // Match Stable's `manualSkewEntryValue`: show neutral `0` when automatic
                // so the field never duplicates "Automatic" and stepping starts from 0°.
                ScopeValue::Uniform(None) => Some(0.0),
                ScopeValue::Mixed | ScopeValue::Empty => None,
            };
        let page_margin_linked_val = match resolve_mixed(
            scope_overrides
                .iter()
                .map(|p| margins_uniform(p.margins_mm.unwrap_or(options.margins_mm))),
        ) {
            ScopeValue::Uniform(v) => v,
            ScopeValue::Mixed | ScopeValue::Empty => None,
        };
        let page_margin_side_vals =
            [Side::Top, Side::Bottom, Side::Left, Side::Right].map(|side| {
                match resolve_mixed(
                    scope_overrides
                        .iter()
                        .map(|p| margin_side(p.margins_mm.unwrap_or(options.margins_mm), side)),
                ) {
                    ScopeValue::Uniform(v) => Some(v),
                    ScopeValue::Mixed | ScopeValue::Empty => None,
                }
            });

        if self.scan.controls_ui.is_none() {
            let doc_output_choice = DocOutputChoice::from_options(&options);
            let doc_output = Select::new(doc_output_options(&strings), doc_output_choice, cx);
            let doc_layout =
                Select::new(doc_layout_options(&strings), Some(options.layout_mode), cx);
            let doc_binarization = Select::new(
                doc_binarization_options(&strings),
                Some(options.binarization),
                cx,
            );
            let doc_despeckle = Select::new(
                doc_despeckle_options(&strings),
                Some(options.despeckle_level),
                cx,
            );

            let m_cfg = margin_field_config();
            let doc_margin_linked = NumberField::new(
                m_cfg,
                margins_uniform(options.margins_mm),
                strings.text("scanCleanup.margins.all"),
                cx,
            );
            let doc_margin_top = NumberField::new(
                m_cfg,
                Some(options.margins_mm.top_mm),
                strings.text(Side::Top.margin_key()),
                cx,
            );
            let doc_margin_bottom = NumberField::new(
                m_cfg,
                Some(options.margins_mm.bottom_mm),
                strings.text(Side::Bottom.margin_key()),
                cx,
            );
            let doc_margin_left = NumberField::new(
                m_cfg,
                Some(options.margins_mm.left_mm),
                strings.text(Side::Left.margin_key()),
                cx,
            );
            let doc_margin_right = NumberField::new(
                m_cfg,
                Some(options.margins_mm.right_mm),
                strings.text(Side::Right.margin_key()),
                cx,
            );
            let doc_dewarp_depth = NumberField::new(
                dewarp_field_config(),
                options.auto_dewarp_depth,
                strings.text("scanCleanup.advanced.autoDewarpDepth"),
                cx,
            );
            let thickness_slider = Slider::new(THICKNESS_RANGE, f32::from(options.thickness), cx);
            let thickness_subs = Self::subscribe_thickness_slider(&thickness_slider, cx);

            let output_info_popover = Popover::new(cx);
            let doc_placement_popover = Popover::new(cx);
            let reset_doc_popover = Popover::new(cx);

            let page_layout = Select::new(page_layout_options(&strings), page_layout_val, cx);
            let page_output = Select::new(
                page_output_options(page_inherited_output, &strings),
                page_output_val,
                cx,
            );
            let page_skew = NumberField::new(
                skew_field_config(),
                page_skew_val,
                strings.text("scanCleanup.settings.manualSkew"),
                cx,
            );
            let page_margin_linked = NumberField::new(
                m_cfg,
                page_margin_linked_val,
                strings.text("scanCleanup.margins.all"),
                cx,
            );
            let page_margin_top = NumberField::new(
                m_cfg,
                page_margin_side_vals[0],
                strings.text(Side::Top.margin_key()),
                cx,
            );
            let page_margin_bottom = NumberField::new(
                m_cfg,
                page_margin_side_vals[1],
                strings.text(Side::Bottom.margin_key()),
                cx,
            );
            let page_margin_left = NumberField::new(
                m_cfg,
                page_margin_side_vals[2],
                strings.text(Side::Left.margin_key()),
                cx,
            );
            let page_margin_right = NumberField::new(
                m_cfg,
                page_margin_side_vals[3],
                strings.text(Side::Right.margin_key()),
                cx,
            );
            let page_placement_popover = Popover::new(cx);
            let apply_scope_popover = Popover::new(cx);

            let mut subs = Vec::new();
            subs.push(cx.subscribe(
                &doc_output,
                |viewer, _, SelectChanged(choice): &SelectChanged<DocOutputChoice>, cx| {
                    let choice = *choice;
                    let opts = viewer.scan_options(cx);
                    match choice {
                        DocOutputChoice::Original => {
                            if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                                ui.synced_doc_output = Some(DocOutputChoice::Original);
                            }
                            if !opts.preserve_original_quality {
                                viewer.scan_edit(|o| o.preserve_original_quality = true, cx);
                            }
                        }
                        other => {
                            let Some(mode) = other.output_mode() else {
                                return;
                            };
                            if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                                ui.synced_doc_output = Some(choice);
                                ui.synced_doc_output_mode = mode;
                            }
                            if opts.preserve_original_quality || opts.output_mode != mode {
                                viewer.scan_edit(
                                    |o| {
                                        o.preserve_original_quality = false;
                                        o.output_mode = mode;
                                    },
                                    cx,
                                );
                            }
                        }
                    }
                },
            ));
            subs.push(cx.subscribe(
                &doc_layout,
                |viewer, _, SelectChanged(mode): &SelectChanged<LayoutMode>, cx| {
                    let mode = *mode;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_layout = mode;
                    }
                    if viewer.scan_options(cx).layout_mode != mode {
                        viewer.scan_edit(|o| o.layout_mode = mode, cx);
                    }
                },
            ));
            subs.push(cx.subscribe(
                &doc_binarization,
                |viewer, _, SelectChanged(method): &SelectChanged<Binarization>, cx| {
                    let method = *method;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_binarization = method;
                    }
                    if viewer.scan_options(cx).binarization != method {
                        viewer.scan_edit(|o| o.binarization = method, cx);
                    }
                },
            ));
            subs.push(cx.subscribe(
                &doc_despeckle,
                |viewer, _, SelectChanged(level): &SelectChanged<Despeckle>, cx| {
                    let level = *level;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_despeckle = level;
                    }
                    if viewer.scan_options(cx).despeckle_level != level {
                        viewer.scan_edit(|o| o.despeckle_level = level, cx);
                    }
                },
            ));
            subs.push(cx.subscribe(
                &doc_margin_linked,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    let Some(mm) = *val else {
                        return;
                    };
                    let next = Margins::all(mm).clamped();
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_margins = next;
                    }
                    if viewer.scan_options(cx).margins_mm != next {
                        viewer.scan_edit(|o| o.margins_mm = next, cx);
                    }
                },
            ));
            for (field, side) in [
                (&doc_margin_top, Side::Top),
                (&doc_margin_bottom, Side::Bottom),
                (&doc_margin_left, Side::Left),
                (&doc_margin_right, Side::Right),
            ] {
                subs.push(cx.subscribe(
                    field,
                    move |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                        let Some(mm) = *val else {
                            return;
                        };
                        let mut next = viewer.scan_options(cx).margins_mm;
                        set_margin_side(&mut next, side, mm);
                        let next = next.clamped();
                        if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                            ui.synced_doc_margins = next;
                        }
                        if viewer.scan_options(cx).margins_mm != next {
                            viewer.scan_edit(|o| o.margins_mm = next, cx);
                        }
                    },
                ));
            }
            subs.push(cx.subscribe(
                &doc_dewarp_depth,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    let next = val.map(|v| {
                        round_tenth(v.clamp(AUTO_DEWARP_DEPTH_MIN, AUTO_DEWARP_DEPTH_MAX))
                    });
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_dewarp_depth = next;
                    }
                    if viewer.scan_options(cx).auto_dewarp_depth != next {
                        viewer.scan_edit(|o| o.auto_dewarp_depth = next, cx);
                    }
                },
            ));

            subs.push(cx.subscribe(
                &page_layout,
                |viewer, _, SelectChanged(layout): &SelectChanged<PageLayout>, cx| {
                    let layout = *layout;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_page_layout = Some(layout);
                    }
                    viewer.scan_edit_scope(|p| p.layout_override = layout, cx);
                },
            ));
            subs.push(cx.subscribe(
                &page_output,
                |viewer, _, SelectChanged(mode): &SelectChanged<Option<OutputMode>>, cx| {
                    let mode = *mode;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_page_output = Some(mode);
                    }
                    viewer.scan_edit_scope(|p| p.output_mode_override = mode, cx);
                },
            ));
            subs.push(cx.subscribe(
                &page_skew,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    let next = val.map(|v| {
                        round_tenth(v.clamp(MANUAL_SKEW_MIN_DEGREES, MANUAL_SKEW_MAX_DEGREES))
                    });
                    // Match Stable's `emitManualSkew`: blurring an automatic page without
                    // changing its displayed baseline (0°) must not write a manual override.
                    let unchanged = viewer
                        .scan
                        .controls_ui
                        .as_ref()
                        .is_some_and(|ui| ui.synced_page_skew == next);
                    if unchanged {
                        return;
                    }
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_page_skew = next;
                    }
                    viewer.scan_edit_scope(|p| p.manual_skew_degrees = next, cx);
                },
            ));
            subs.push(cx.subscribe(
                &page_margin_linked,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    let Some(mm) = *val else {
                        return;
                    };
                    let next = Margins::all(mm).clamped();
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_page_margin_linked = Some(next.top_mm);
                        ui.synced_page_margin_sides = [Some(next.top_mm); 4];
                    }
                    viewer.scan_edit_scope(|p| p.margins_mm = Some(next), cx);
                },
            ));
            for (idx, (field, side)) in [
                (&page_margin_top, Side::Top),
                (&page_margin_bottom, Side::Bottom),
                (&page_margin_left, Side::Left),
                (&page_margin_right, Side::Right),
            ]
            .into_iter()
            .enumerate()
            {
                subs.push(cx.subscribe(
                    field,
                    move |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                        let Some(mm) = *val else {
                            return;
                        };
                        let clamped = mm.clamp(0.0, MARGIN_MAX_MM);
                        if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                            ui.synced_page_margin_sides[idx] = Some(clamped);
                        }
                        let doc_margins = viewer.scan_options(cx).margins_mm;
                        viewer.scan_edit_scope(
                            |p| {
                                let mut m = p.margins_mm.unwrap_or(doc_margins);
                                set_margin_side(&mut m, side, clamped);
                                p.margins_mm = Some(m.clamped());
                            },
                            cx,
                        );
                    },
                ));
            }

            let ui = ScanControlsUi {
                scroll: ScrollHandle::new(),
                doc_output,
                doc_layout,
                doc_binarization,
                doc_despeckle,
                doc_margin_linked,
                doc_margin_top,
                doc_margin_bottom,
                doc_margin_left,
                doc_margin_right,
                doc_dewarp_depth,
                thickness_slider,
                thickness_subs,
                synced_thickness: options.thickness,
                live_thickness: None,
                output_info_popover,
                doc_placement_popover,
                reset_doc_popover,
                page_layout,
                page_output,
                page_skew,
                page_margin_linked,
                page_margin_top,
                page_margin_bottom,
                page_margin_left,
                page_margin_right,
                page_placement_popover,
                apply_scope_popover,
                synced_language: lang,
                synced_doc_output: doc_output_choice,
                synced_doc_output_mode: options.output_mode,
                synced_doc_layout: options.layout_mode,
                synced_doc_binarization: options.binarization,
                synced_doc_despeckle: options.despeckle_level,
                synced_doc_margins: options.margins_mm,
                synced_doc_dewarp_depth: options.auto_dewarp_depth,
                synced_page_key: page_key,
                synced_page_layout: page_layout_val,
                synced_page_output: page_output_val,
                synced_page_inherited_output: page_inherited_output,
                synced_page_skew: page_skew_val,
                synced_page_margin_linked: page_margin_linked_val,
                synced_page_margin_sides: page_margin_side_vals,
                _subscriptions: subs,
            };
            let handles = ui.handles();
            self.scan.controls_ui = Some(ui);
            return handles;
        }

        // Sync existing entities from external changes (undo/redo/reset/page/locale switches).
        let needs_slider_rebuild = self
            .scan
            .controls_ui
            .as_ref()
            .is_some_and(|ui| ui.synced_thickness != options.thickness);
        if needs_slider_rebuild {
            let new_slider = Slider::new(THICKNESS_RANGE, f32::from(options.thickness), cx);
            let new_subs = Self::subscribe_thickness_slider(&new_slider, cx);
            if let Some(ui) = self.scan.controls_ui.as_mut() {
                ui.thickness_slider = new_slider;
                ui.thickness_subs = new_subs;
                ui.synced_thickness = options.thickness;
                ui.live_thickness = None;
            }
        }

        let Some(ui) = self.scan.controls_ui.as_mut() else {
            unreachable!("controls_ui initialized above");
        };

        let lang_changed = ui.synced_language != lang;
        let next_doc_output = DocOutputChoice::from_options(&options);
        let doc_output_changed = ui.synced_doc_output != next_doc_output;
        let doc_output_mode_changed = ui.synced_doc_output_mode != options.output_mode;
        if lang_changed {
            ui.synced_language = lang;
            let next_doc_output_opts = doc_output_options(&strings);
            let next_doc_layout = doc_layout_options(&strings);
            let next_bin = doc_binarization_options(&strings);
            let next_despeckle = doc_despeckle_options(&strings);
            let next_page_layout = page_layout_options(&strings);
            ui.doc_output
                .update(cx, |s, cx| s.set_options(next_doc_output_opts, cx));
            ui.doc_layout
                .update(cx, |s, cx| s.set_options(next_doc_layout, cx));
            ui.doc_binarization
                .update(cx, |s, cx| s.set_options(next_bin, cx));
            ui.doc_despeckle
                .update(cx, |s, cx| s.set_options(next_despeckle, cx));
            ui.page_layout
                .update(cx, |s, cx| s.set_options(next_page_layout, cx));
            // Reformat decimal separators for the newly active locale.
            let dewarp_val = options.auto_dewarp_depth;
            ui.doc_dewarp_depth
                .update(cx, |f, cx| f.set_value(dewarp_val, None, cx));
            ui.page_skew
                .update(cx, |f, cx| f.set_value(page_skew_val, None, cx));
        }
        if lang_changed
            || doc_output_mode_changed
            || ui.synced_page_inherited_output != page_inherited_output
        {
            ui.synced_doc_output_mode = options.output_mode;
            ui.synced_page_inherited_output = page_inherited_output;
            let next_page_output = page_output_options(page_inherited_output, &strings);
            ui.page_output
                .update(cx, |s, cx| s.set_options(next_page_output, cx));
        }

        if doc_output_changed {
            ui.synced_doc_output = next_doc_output;
            ui.doc_output
                .update(cx, |s, cx| s.set_selected(next_doc_output, cx));
        }
        if ui.synced_doc_layout != options.layout_mode {
            ui.synced_doc_layout = options.layout_mode;
            ui.doc_layout
                .update(cx, |s, cx| s.set_selected(Some(options.layout_mode), cx));
        }
        if ui.synced_doc_binarization != options.binarization {
            ui.synced_doc_binarization = options.binarization;
            ui.doc_binarization
                .update(cx, |s, cx| s.set_selected(Some(options.binarization), cx));
        }
        if ui.synced_doc_despeckle != options.despeckle_level {
            ui.synced_doc_despeckle = options.despeckle_level;
            ui.doc_despeckle.update(cx, |s, cx| {
                s.set_selected(Some(options.despeckle_level), cx)
            });
        }
        if ui.synced_doc_margins != options.margins_mm {
            ui.synced_doc_margins = options.margins_mm;
            let uniform = margins_uniform(options.margins_mm);
            ui.doc_margin_linked
                .update(cx, |f, cx| f.set_value(uniform, None, cx));
            ui.doc_margin_top.update(cx, |f, cx| {
                f.set_value(Some(options.margins_mm.top_mm), None, cx)
            });
            ui.doc_margin_bottom.update(cx, |f, cx| {
                f.set_value(Some(options.margins_mm.bottom_mm), None, cx)
            });
            ui.doc_margin_left.update(cx, |f, cx| {
                f.set_value(Some(options.margins_mm.left_mm), None, cx)
            });
            ui.doc_margin_right.update(cx, |f, cx| {
                f.set_value(Some(options.margins_mm.right_mm), None, cx)
            });
        }
        if ui.synced_doc_dewarp_depth != options.auto_dewarp_depth {
            ui.synced_doc_dewarp_depth = options.auto_dewarp_depth;
            ui.doc_dewarp_depth
                .update(cx, |f, cx| f.set_value(options.auto_dewarp_depth, None, cx));
        }

        let page_changed = ui.synced_page_key != page_key;
        if page_changed {
            ui.synced_page_key = page_key;
        }
        if page_changed || ui.synced_page_layout != page_layout_val {
            ui.synced_page_layout = page_layout_val;
            ui.page_layout
                .update(cx, |s, cx| s.set_selected(page_layout_val, cx));
        }
        if page_changed || ui.synced_page_output != page_output_val {
            ui.synced_page_output = page_output_val;
            ui.page_output
                .update(cx, |s, cx| s.set_selected(page_output_val, cx));
        }
        if page_changed || ui.synced_page_skew != page_skew_val {
            ui.synced_page_skew = page_skew_val;
            ui.page_skew
                .update(cx, |f, cx| f.set_value(page_skew_val, None, cx));
        }
        if page_changed || ui.synced_page_margin_linked != page_margin_linked_val {
            ui.synced_page_margin_linked = page_margin_linked_val;
            ui.page_margin_linked
                .update(cx, |f, cx| f.set_value(page_margin_linked_val, None, cx));
        }
        if page_changed || ui.synced_page_margin_sides != page_margin_side_vals {
            ui.synced_page_margin_sides = page_margin_side_vals;
            ui.page_margin_top
                .update(cx, |f, cx| f.set_value(page_margin_side_vals[0], None, cx));
            ui.page_margin_bottom
                .update(cx, |f, cx| f.set_value(page_margin_side_vals[1], None, cx));
            ui.page_margin_left
                .update(cx, |f, cx| f.set_value(page_margin_side_vals[2], None, cx));
            ui.page_margin_right
                .update(cx, |f, cx| f.set_value(page_margin_side_vals[3], None, cx));
        }

        ui.handles()
    }

    /// The control rows, in keyboard order.
    pub(super) fn scan_rows(&self, cx: &App) -> Vec<Row> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };
        let document = shared.read(cx);
        let review = &document.scan;
        let options = &review.options;
        let strings = &cx.global::<Settings>().active.strings;
        let t = |key: &'static str| strings.text(key).to_owned();
        let on_off = |on: bool| {
            t(if on {
                "scanCleanup.settingsBadges.values.enabled"
            } else {
                "scanCleanup.settingsBadges.values.disabled"
            })
        };
        let page = self.scan.page;
        let page_override = options.page(page);
        let selected_pages = self.scan_selected_pages();
        let scope_overrides = self.scan_scope_overrides(options);
        let mixed_label = t("scanCleanup.settings.mixed");
        let row = |act, label: String, value: String| Row {
            act,
            label,
            value,
            enabled: true,
        };
        let toggle = |act, label: String, on: bool| row(act, label, on_off(on));
        let mut rows = vec![
            row(Act::Back, t("common.back"), String::new()),
            Row {
                enabled: review.can_undo(),
                ..row(Act::Undo, t("toolbar.undo"), String::new())
            },
            Row {
                enabled: review.can_redo(),
                ..row(Act::Redo, t("toolbar.redo"), String::new())
            },
            Row {
                enabled: self.scan.zoom > PREVIEW_ZOOM_MIN + 0.001,
                ..row(
                    Act::ZoomOut,
                    t("scanCleanup.preview.zoomOut"),
                    String::new(),
                )
            },
            row(
                Act::ZoomReset,
                if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                    t("scanCleanup.preview.zoomFit")
                } else {
                    fill(
                        strings.text("scanCleanup.preview.zoomValue"),
                        &[("zoom", (self.scan.zoom * 100.0).round().to_string())],
                    )
                },
                String::new(),
            ),
            Row {
                enabled: self.scan.zoom < PREVIEW_ZOOM_MAX - 0.001,
                ..row(Act::ZoomIn, t("scanCleanup.preview.zoomIn"), String::new())
            },
        ];
        let generation = document.generation;
        let detecting = review.detecting.is_some();
        if review.run.is_some() || review.has_queued_run() {
            rows.push(row(Act::StopRun, t("common.cancel"), String::new()));
        } else {
            rows.push(row(Act::CleanUp, t("scanCleanup.cleanUp"), String::new()));
            let clean_pages_label = if selected_pages.len() >= 2 {
                fill(
                    strings.text("scanCleanup.cleanUpPages"),
                    &[("count", selected_pages.len().to_string())],
                )
            } else {
                let target_page = selected_pages.first().copied().unwrap_or(self.scan.page);
                fill(
                    strings.text("scanCleanup.cleanUpPage"),
                    &[("page", target_page.to_string())],
                )
            };
            rows.push(row(Act::CleanUpPage, clean_pages_label, String::new()));
        }
        if detecting || review.ended(generation).is_some() {
            rows.push(row(
                Act::Detection,
                t(if detecting {
                    "scanCleanup.detectAll.cancelDetection"
                } else {
                    "scanCleanup.detectAll.action"
                }),
                String::new(),
            ));
        }
        rows.extend([
            row(
                Act::Output,
                t("scanCleanup.output.label"),
                t(output_key(options.output_mode)),
            ),
            row(
                Act::Binarization,
                t("scanCleanup.advanced.binarization.label"),
                t(binarization_key(options.binarization)),
            ),
            row(
                Act::Layout,
                t("scanCleanup.layout.label"),
                t(layout_key(options.layout_mode)),
            ),
        ]);
        let pages = review
            .current(document.generation)
            .map_or(&[][..], |records| records.pages.as_slice());
        if show_reading_order(options, pages, self.scan_page_count()) {
            rows.push(row(
                Act::ReadingOrder,
                t("scanCleanup.layout.readingOrder"),
                t(match options.reading_order {
                    ReadingOrder::Ltr => "scanCleanup.layout.leftToRight",
                    ReadingOrder::Rtl => "scanCleanup.layout.rightToLeft",
                }),
            ));
        }
        rows.extend([
            toggle(Act::Crop, t("scanCleanup.crop.label"), options.crop),
            toggle(
                Act::SkipBlank,
                t("scanCleanup.crop.skipBlank"),
                options.skip_blank_pages,
            ),
            toggle(
                Act::MatchSize,
                t("scanCleanup.pageSize.match"),
                options.match_page_size,
            ),
            row(
                Act::Alignment,
                t("scanCleanup.settings.contentPlacement"),
                t(alignment_key(options.page_alignment)),
            ),
        ]);
        let margins = options.margins_mm;
        for side in Side::ALL {
            let mm = match side {
                Side::Left => margins.left_mm,
                Side::Top => margins.top_mm,
                Side::Right => margins.right_mm,
                Side::Bottom => margins.bottom_mm,
            };
            rows.push(row(
                Act::Margin(side),
                t(side.margin_key()),
                format!("{mm}"),
            ));
        }
        rows.extend([
            toggle(
                Act::Lossless,
                t("scanCleanup.output.preserveOriginalQuality"),
                options.preserve_original_quality,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Illumination,
                    t("scanCleanup.advanced.normalizeIllumination"),
                    options.normalize_illumination,
                )
            },
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Dewarp,
                    t("scanCleanup.advanced.autoDewarp"),
                    options.auto_dewarp,
                )
            },
        ]);
        if options.auto_dewarp && !options.preserve_original_quality {
            let depth_val = options.auto_dewarp_depth.map_or_else(
                || t("scanCleanup.advanced.autoDewarpDepthAutomatic"),
                |depth| format!("{depth:.1}"),
            );
            rows.push(row(
                Act::DewarpDepth,
                t("scanCleanup.advanced.autoDewarpDepth"),
                depth_val,
            ));
        }
        rows.extend([
            row(
                Act::Despeckle,
                t("scanCleanup.advanced.despeckle.label"),
                t(despeckle_key(options.despeckle_level)),
            ),
            row(
                Act::Thickness,
                t("scanCleanup.advanced.bwThreshold.label"),
                options.thickness.to_string(),
            ),
            Row {
                enabled: *options != Options::default(),
                ..row(
                    Act::ResetDocument,
                    t("scanCleanup.settingsBadges.reset"),
                    String::new(),
                )
            },
        ]);

        rows.push(row(
            Act::Page,
            t("scanCleanup.pages.title"),
            fill(
                strings.text("scanCleanup.preview.page"),
                &[
                    ("page", page.to_string()),
                    ("total", self.scan_page_count().to_string()),
                ],
            ),
        ));

        let records = review.current(generation);
        let flagged = findings::flagged_pages(
            self.scan_page_count(),
            records.map(Arc::as_ref),
            options,
            &review.acknowledged_size_pages,
        );
        if !flagged.is_empty() {
            let needs_review = fill(
                strings.text("scanCleanup.pages.needsReview"),
                &[("count", flagged.len().to_string())],
            );
            rows.push(row(
                Act::PrevFlagged,
                format!("← {needs_review}"),
                String::new(),
            ));
            rows.push(row(
                Act::NextFlagged,
                format!("→ {needs_review}"),
                String::new(),
            ));
        }

        let current_record = records.and_then(|r| r.page(page));
        let current_size = options
            .match_page_size
            .then(|| records.and_then(|r| r.size_review(page)))
            .flatten();
        let current_findings = findings::page_findings(
            current_record,
            &page_override,
            current_size,
            review.acknowledged_size_pages.contains(&page),
        );
        for finding in current_findings {
            for answer in findings::answers(finding, current_record, current_size) {
                rows.push(row(
                    Act::FindingAction(answer),
                    t(findings::answer_label_key(
                        answer,
                        current_record,
                        current_size,
                    )),
                    String::new(),
                ));
            }
        }

        let scope_value = match self.scan.scope {
            EditScope::Page => fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            ),
            EditScope::Selected => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::All => t("scanCleanup.settings.applyScopes.allPages"),
        };
        rows.push(row(
            Act::PageScope,
            t("scanCleanup.settings.override"),
            scope_value,
        ));
        rows.push(row(
            Act::CopyToScope,
            t("scanCleanup.settings.applyThisPageTo"),
            t(copy_scope_key(self.scan.copy_scope)),
        ));

        let rotation_val = match resolve_mixed(scope_overrides.iter().map(|p| p.rotation_degrees)) {
            ScopeValue::Uniform(deg) => fill(
                strings.text("scanCleanup.settings.rotationDegrees"),
                &[("value", deg.to_string())],
            ),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let layout_val = match resolve_mixed(scope_overrides.iter().map(|p| p.layout_override)) {
            ScopeValue::Uniform(layout) => t(page_layout_key(layout)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let output_val = match resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override))
        {
            ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
            ScopeValue::Uniform(Some(mode)) => t(output_key(mode)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let include_val = match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded)) {
            ScopeValue::Uniform(included) => on_off(included),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };

        let skew_val = match resolve_mixed(scope_overrides.iter().map(|p| p.manual_skew_degrees)) {
            ScopeValue::Uniform(None) => t("scanCleanup.settings.automatic"),
            ScopeValue::Uniform(Some(deg)) => format!("{deg:+.1}°"),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };

        rows.extend([
            row(
                Act::Rotation,
                t("scanCleanup.settings.rotation"),
                rotation_val,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..row(
                    Act::PageSkew,
                    t("scanCleanup.settings.manualSkew"),
                    skew_val,
                )
            },
            row(Act::PageLayout, t("scanCleanup.layout.label"), layout_val),
        ]);
        let cutter_x =
            self.scan_cutter_x(self.scan_current_preview(), &page_override, current_record);
        if let Some(x) = cutter_x {
            let mode_label = t(if page_override.manual_split.is_some() {
                "scanCleanup.settings.manual"
            } else {
                "scanCleanup.settings.automatic"
            });
            rows.push(row(
                Act::ManualSplit,
                t("scanCleanup.settings.manualSplit"),
                format!("{:.1}% · {mode_label}", x * 100.0),
            ));
        }
        rows.extend([
            row(
                Act::PageOutput,
                t("scanCleanup.output.pageLabel"),
                output_val,
            ),
            row(
                Act::Include,
                t("scanCleanup.pages.includeInOutput"),
                include_val,
            ),
        ]);
        for side in Side::ALL {
            let side_val = match resolve_mixed(scope_overrides.iter().map(|p| {
                let m = p.margins_mm.unwrap_or(options.margins_mm);
                match side {
                    Side::Left => m.left_mm,
                    Side::Top => m.top_mm,
                    Side::Right => m.right_mm,
                    Side::Bottom => m.bottom_mm,
                }
            })) {
                ScopeValue::Uniform(mm) => format!("{mm}"),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(Act::PageMargin(side), t(side.margin_key()), side_val));
        }
        let has_page_margins = scope_overrides.iter().any(|p| p.margins_mm.is_some());
        if has_page_margins {
            rows.push(row(
                Act::ResetPageMargins,
                t("scanCleanup.settings.resetToDocument"),
                String::new(),
            ));
        }
        let placement_halves: Vec<Half> = self
            .scan_current_preview()
            .filter(|shown| !shown.outputs.is_empty())
            .map(|shown| shown.outputs.iter().map(|o| o.half).collect())
            .unwrap_or_else(|| vec![Half::Full]);
        for half in placement_halves {
            let placement_val = match resolve_mixed(
                scope_overrides
                    .iter()
                    .map(|p| p.placement_overrides.get(half).copied()),
            ) {
                ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
                ScopeValue::Uniform(Some(alignment)) => t(alignment_key(alignment)),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(
                Act::PagePlacement(half),
                format!(
                    "{} · {}",
                    t("scanCleanup.settings.contentPlacement"),
                    t(half_key(half))
                ),
                placement_val,
            ));
        }
        let zone_mode_val = match self.scan.zone_mode {
            ZoneToolMode::Off => t("scanCleanup.settingsBadges.values.disabled"),
            ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
            ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
        };
        rows.push(Row {
            enabled: !options.preserve_original_quality,
            ..row(Act::ZoneMode, t("scanCleanup.zones.toggle"), zone_mode_val)
        });
        if !options.preserve_original_quality
            && (self.scan.zone_mode == ZoneToolMode::Picture
                || !page_override.manual_zones.picture.is_empty())
        {
            let active_layer = match self.scan.selected_zone {
                Some((ZoneKind::Picture, idx)) => page_override
                    .manual_zones
                    .picture
                    .get(idx)
                    .map_or(self.scan.zone_layer, |z| z.layer),
                _ => self.scan.zone_layer,
            };
            rows.push(row(
                Act::ZoneLayer,
                t("scanCleanup.zones.advanced.layerLabel"),
                t(zone_layer_key(active_layer)),
            ));
        }
        if !options.preserve_original_quality && self.scan.zone_mode != ZoneToolMode::Off {
            let kind_label = match self.scan.zone_mode {
                ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
                ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
                ZoneToolMode::Off => String::new(),
            };
            rows.push(row(
                Act::AddZone,
                format!("+ {} · {kind_label}", t("scanCleanup.zones.kindLabel")),
                String::new(),
            ));
        }
        for (idx, zone) in page_override.manual_zones.picture.iter().enumerate() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.picture")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Picture, idx),
                label,
                t(zone_layer_key(zone.layer)),
            ));
        }
        let pic_count = page_override.manual_zones.picture.len();
        for idx in 0..page_override.manual_zones.fill.len() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (pic_count + idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.fill")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Fill, idx),
                label,
                String::new(),
            ));
        }
        if !page_override.manual_zones.is_empty() {
            rows.push(row(
                Act::DeleteZone,
                t("scanCleanup.zones.delete"),
                String::new(),
            ));
        }
        if let Some(shown) = self.scan_current_preview() {
            for output in &shown.outputs {
                if output.content.is_none() {
                    continue;
                }
                let half = output.half;
                let half_text = t(half_key(half));
                let manual = page_override.manual_content_boxes.get(half).is_some();
                rows.push(row(
                    Act::ContentBox(half),
                    format!("{} · {half_text}", t("scanCleanup.settings.contentBox")),
                    t(if manual {
                        "scanCleanup.settings.manual"
                    } else {
                        "scanCleanup.settings.automatic"
                    }),
                ));
                let area = self.scan_box(shown, output, &page_override);
                for side in Side::ALL {
                    let label = fill(
                        strings.text("scanCleanup.preview.resizeContent"),
                        &[
                            ("half", half_text.clone()),
                            ("direction", t(side.direction_key())),
                        ],
                    );
                    let value = area.map_or_else(String::new, |area| {
                        format!("{:.1}%", area.side(side) * 100.0)
                    });
                    rows.push(Row {
                        enabled: area.is_some(),
                        ..row(Act::Edge(half, side), label, value)
                    });
                }
            }
        }
        let (reset_label, reset_enabled) = match self.scan_scope_pages() {
            None => (
                t("scanCleanup.settings.resetPage"),
                !options.page_override_defaults.is_default() || !options.page_overrides.is_empty(),
            ),
            Some(pages) if pages.len() >= 2 => (
                fill(
                    strings.text("scanCleanup.settings.resetPages"),
                    &[("count", pages.len().to_string())],
                ),
                pages.iter().any(|p| options.page_overrides.contains_key(p)),
            ),
            Some(_) => (
                t("scanCleanup.settings.resetPage"),
                options.page_overrides.contains_key(&page),
            ),
        };
        rows.push(Row {
            enabled: reset_enabled,
            ..row(Act::ResetPage, reset_label, String::new())
        });
        rows
    }

    /// Applies a row: `delta` is -1 or 1 for Left and Right, 0 for Enter, Space or a click.
    pub(super) fn scan_apply(
        &mut self,
        act: Act,
        delta: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let forward = if delta == 0 { 1 } else { delta };
        let page = self.scan.page;
        match act {
            Act::Back => {
                if delta == 0 {
                    self.close_scan(window, cx)
                }
            }
            Act::Undo | Act::Redo => {
                if delta == 0 {
                    self.scan_step(act == Act::Redo, cx)
                }
            }
            Act::ZoomOut => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom - PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::ZoomReset => {
                if delta == 0 {
                    let target = if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                        2.0
                    } else {
                        PREVIEW_ZOOM_MIN
                    };
                    self.scan_set_zoom(target, cx);
                }
            }
            Act::ZoomIn => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom + PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::Detection => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let pages = self.scan_page_count();
                    shared.update(cx, |document, cx| {
                        if document.scan.detecting.is_some() {
                            document.stop_scan_detection(cx);
                        } else {
                            document.scan.retry();
                            document.ensure_scan_detection(pages, cx);
                        }
                    });
                }
            }
            Act::CleanUp | Act::CleanUpPage => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let Some(view) = &self.document else {
                        return;
                    };
                    let page_boxes = view.pages.as_slice().into();
                    let revision = view.revision.clone();
                    let shown = self.shown_generation();
                    let pages = (act == Act::CleanUpPage).then(|| self.scan_selected_pages());
                    let source = cx.weak_entity();
                    let started = shared.update(cx, |document, cx| {
                        document
                            .current(shown)
                            .map_err(|_| "scanCleanup.documentChangedBeforeRun")?;
                        document.start_scan_run(
                            pages.clone(),
                            page_boxes,
                            source,
                            Some(&revision),
                            cx,
                        )
                    });
                    self.record(json!({"event": "scan-run", "pages": pages,
                        "refused": started.err()}));
                    self.scan.refused = started.err();
                }
            }
            Act::StopRun => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    shared.update(cx, |document, cx| document.stop_scan_run(cx));
                }
            }
            Act::Output => self.scan_edit(
                |o| o.output_mode = cycle(OutputMode::ALL, o.output_mode, forward),
                cx,
            ),
            Act::Binarization => self.scan_edit(
                |o| o.binarization = cycle(Binarization::ALL, o.binarization, forward),
                cx,
            ),
            Act::Layout => self.scan_edit(
                |o| o.layout_mode = cycle(LayoutMode::ALL, o.layout_mode, forward),
                cx,
            ),
            Act::ReadingOrder => self.scan_edit(
                |o| o.reading_order = cycle(ReadingOrder::ALL, o.reading_order, forward),
                cx,
            ),
            Act::Crop => self.scan_edit(|o| o.crop = !o.crop, cx),
            Act::SkipBlank => self.scan_edit(|o| o.skip_blank_pages = !o.skip_blank_pages, cx),
            Act::MatchSize => self.scan_edit(|o| o.match_page_size = !o.match_page_size, cx),
            Act::Alignment => self.scan_edit(
                |o| o.page_alignment = cycle(Alignment::ALL, o.page_alignment, forward),
                cx,
            ),
            Act::Margin(side) => {
                if delta != 0 {
                    self.scan_edit(
                        |o| {
                            let m = &mut o.margins_mm;
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            *m = Margins::clamped(*m);
                        },
                        cx,
                    )
                }
            }
            Act::Lossless => self.scan_edit(
                |o| o.preserve_original_quality = !o.preserve_original_quality,
                cx,
            ),
            Act::Illumination => {
                self.scan_edit(|o| o.normalize_illumination = !o.normalize_illumination, cx)
            }
            Act::Dewarp => self.scan_edit(|o| o.auto_dewarp = !o.auto_dewarp, cx),
            Act::DewarpDepth => {
                if delta == 0 {
                    self.scan_edit(|o| o.auto_dewarp_depth = None, cx);
                } else {
                    self.scan_edit(
                        |o| {
                            o.auto_dewarp_depth =
                                Some(step_dewarp_depth(o.auto_dewarp_depth, delta))
                        },
                        cx,
                    );
                }
            }
            Act::Despeckle => self.scan_edit(
                |o| o.despeckle_level = cycle(Despeckle::ALL, o.despeckle_level, forward),
                cx,
            ),
            Act::Thickness => {
                if delta != 0 {
                    self.scan_edit(
                        |o| o.thickness = (o.thickness + delta as i8).clamp(-5, 5),
                        cx,
                    )
                }
            }
            Act::ResetDocument => {
                if delta == 0 {
                    self.scan_edit(|o| *o = Options::default(), cx)
                }
            }
            Act::Page => self.scan_page_to(page.saturating_add_signed(forward), cx),
            Act::PrevFlagged | Act::NextFlagged => {
                if delta == 0
                    && let Some(shared) = self.shared()
                {
                    let document = shared.read(cx);
                    let flagged = findings::flagged_pages(
                        self.scan_page_count(),
                        document.scan.current(document.generation).map(Arc::as_ref),
                        &document.scan.options,
                        &document.scan.acknowledged_size_pages,
                    );
                    if let Some(target) =
                        findings::step_flagged_page(page, &flagged, act == Act::NextFlagged)
                    {
                        self.scan_page_to(target, cx);
                    }
                }
            }
            Act::FindingAction(answer) => {
                if delta == 0 {
                    match answer {
                        FindingAnswer::CheckCrop(half) => {
                            let rows = self.scan_rows(cx);
                            if let Some(target_row) = rows
                                .iter()
                                .position(|r| r.act == Act::ContentBox(half))
                                .or_else(|| {
                                    rows.iter()
                                        .position(|r| r.act == Act::Edge(half, Side::Left))
                                })
                            {
                                self.scan.row = target_row;
                                self.record(json!({"event": "scan-finding-check-crop", "page": page, "half": half.id()}));
                            }
                        }
                        FindingAnswer::KeepThisSize => {
                            if let Some(shared) = self.shared().cloned() {
                                shared.update(cx, |document, cx| {
                                    if document.scan.acknowledge_size_page(page) {
                                        cx.notify();
                                    }
                                });
                                self.record(
                                    json!({"event": "scan-finding-keep-size", "page": page}),
                                );
                            }
                        }
                        other => {
                            let record = self.shared().and_then(|shared| {
                                let doc = shared.read(cx);
                                doc.scan
                                    .current(doc.generation)
                                    .and_then(|r| r.page(page))
                                    .cloned()
                            });
                            self.scan_edit(
                                |options| {
                                    options.edit_page(page, |p| {
                                        findings::apply_override_answer(other, record.as_ref(), p);
                                    })
                                },
                                cx,
                            );
                            self.record(json!({"event": "scan-finding-answer", "page": page, "answer": format!("{other:?}")}));
                        }
                    }
                }
            }
            Act::PageScope => {
                self.scan.scope = cycle(EditScope::ALL, self.scan.scope, forward);
                self.record(
                    json!({"event": "scan-scope", "scope": format!("{:?}", self.scan.scope)}),
                );
            }
            Act::CopyToScope => {
                if delta != 0 {
                    self.scan.copy_scope = cycle(CopyScope::ALL, self.scan.copy_scope, delta);
                } else {
                    let total = self.scan_page_count();
                    let selected = self.scan_selected_pages();
                    let copy_scope = self.scan.copy_scope;
                    self.scan_edit(
                        |o| o.copy_page_to_scope(page, total, &selected, copy_scope),
                        cx,
                    );
                    self.record(json!({"event": "scan-copy-scope", "page": page, "scope": format!("{copy_scope:?}")}));
                }
            }
            Act::Rotation => {
                let options = self.scan_options(cx);
                let current = options.page(page).rotation_degrees;
                let turn = (i32::from(current) + 90 * forward).rem_euclid(360) as u16;
                self.scan_edit_scope(|p| p.rotate_to(turn), cx);
            }
            Act::PageSkew => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.manual_skew_degrees = None, cx);
                } else {
                    let options = self.scan_options(cx);
                    let next = step_manual_skew(options.page(page).manual_skew_degrees, delta);
                    self.scan_edit_scope(|p| p.manual_skew_degrees = Some(next), cx);
                }
            }
            Act::PageLayout => {
                let options = self.scan_options(cx);
                let next = cycle(PageLayout::ALL, options.page(page).layout_override, forward);
                self.scan_edit_scope(|p| p.layout_override = next, cx);
            }
            Act::ManualSplit => {
                if delta == 0 {
                    self.scan_edit(|o| o.edit_page(page, |p| p.manual_split = None), cx);
                    self.record(json!({"event": "scan-cutter-reset", "page": page}));
                } else {
                    let options = self.scan_options(cx);
                    let own = options.page(page);
                    let record = self.shared().and_then(|shared| {
                        let doc = shared.read(cx);
                        doc.scan
                            .current(doc.generation)
                            .and_then(|r| r.page(page))
                            .cloned()
                    });
                    let base = self
                        .scan_cutter_x(self.scan_current_preview(), &own, record.as_ref())
                        .unwrap_or(0.5);
                    let next_x = clamp_split_x(base + NUDGE * f64::from(delta));
                    let rotation = own.rotation_degrees;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                p.manual_split = Some(Split {
                                    x_normalized: next_x,
                                    rotation_degrees: rotation,
                                });
                            })
                        },
                        cx,
                    );
                    self.record(json!({"event": "scan-cutter", "page": page, "x": next_x}));
                }
            }
            Act::PageOutput => {
                let options = self.scan_options(cx);
                let all: Vec<Option<OutputMode>> = std::iter::once(None)
                    .chain(OutputMode::ALL[1..].iter().copied().map(Some))
                    .collect();
                let next = cycle(&all, options.page(page).output_mode_override, forward);
                self.scan_edit_scope(|p| p.output_mode_override = next, cx);
            }
            Act::Include => {
                let options = self.scan_options(cx);
                let scope_overrides = self.scan_scope_overrides(&options);
                let next_excluded = match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded))
                {
                    ScopeValue::Uniform(included) => included,
                    ScopeValue::Mixed | ScopeValue::Empty => false,
                };
                self.scan_edit_scope(|p| p.excluded = next_excluded, cx);
            }
            Act::PageMargin(side) => {
                if delta != 0 {
                    let doc_margins = self.scan_options(cx).margins_mm;
                    self.scan_edit_scope(
                        |p| {
                            let mut m = p.margins_mm.unwrap_or(doc_margins);
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            p.margins_mm = Some(m.clamped());
                        },
                        cx,
                    );
                }
            }
            Act::ResetPageMargins => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.margins_mm = None, cx);
                }
            }
            Act::PagePlacement(half) => {
                let options = self.scan_options(cx);
                let all: Vec<Option<Alignment>> = std::iter::once(None)
                    .chain(Alignment::ALL.iter().copied().map(Some))
                    .collect();
                let current = options.page(page).placement_overrides.get(half).copied();
                let next = cycle(&all, current, forward);
                self.scan_edit_scope(|p| p.placement_overrides.set(half, next), cx);
            }
            Act::ZoneMode => {
                self.scan.zone_mode = cycle(ZoneToolMode::ALL, self.scan.zone_mode, forward);
                self.scan.zone_drag = None;
                self.record(
                    json!({"event": "scan-zone-mode", "mode": format!("{:?}", self.scan.zone_mode)}),
                );
            }
            Act::ZoneLayer => {
                let next = cycle(PictureZoneLayer::ALL, self.scan.zone_layer, forward);
                self.scan.zone_layer = next;
                if let Some((ZoneKind::Picture, idx)) = self.scan.selected_zone {
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                if let Some(zone) = p.manual_zones.picture.get_mut(idx) {
                                    zone.layer = next;
                                }
                            })
                        },
                        cx,
                    );
                }
            }
            Act::AddZone => {
                if delta == 0 && self.scan.zone_mode != ZoneToolMode::Off {
                    let options = self.scan_options(cx);
                    let rotation = options.page(page).rotation_degrees;
                    let poly = ZonePolygon::rectangle(0.25, 0.25, 0.5, 0.5, rotation);
                    let mode = self.scan.zone_mode;
                    let layer = self.scan.zone_layer;
                    let mut new_sel = None;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match mode {
                                ZoneToolMode::Picture => {
                                    p.manual_zones.picture.push(PictureZone {
                                        polygon: poly.clone(),
                                        layer,
                                    });
                                    new_sel =
                                        Some((ZoneKind::Picture, p.manual_zones.picture.len() - 1));
                                }
                                ZoneToolMode::Fill => {
                                    p.manual_zones.fill.push(poly.clone());
                                    new_sel = Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                                }
                                ZoneToolMode::Off => {}
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = new_sel;
                    self.record(json!({"event": "scan-zone-added", "page": page, "mode": format!("{mode:?}")}));
                }
            }
            Act::ZoneItem(kind, idx) => {
                if delta == 0 {
                    self.scan.selected_zone = Some((kind, idx));
                    if kind == ZoneKind::Picture
                        && let Some(layer) = self
                            .scan_options(cx)
                            .page(page)
                            .manual_zones
                            .picture
                            .get(idx)
                            .map(|z| z.layer)
                    {
                        self.scan.zone_layer = layer;
                    }
                }
            }
            Act::DeleteZone => {
                if delta == 0 {
                    let selected = self.scan.selected_zone;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match selected {
                                Some((ZoneKind::Picture, idx))
                                    if idx < p.manual_zones.picture.len() =>
                                {
                                    p.manual_zones.picture.remove(idx);
                                }
                                Some((ZoneKind::Fill, idx)) if idx < p.manual_zones.fill.len() => {
                                    p.manual_zones.fill.remove(idx);
                                }
                                _ => {
                                    if !p.manual_zones.fill.is_empty() {
                                        p.manual_zones.fill.pop();
                                    } else {
                                        p.manual_zones.picture.pop();
                                    }
                                }
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = None;
                    self.record(json!({"event": "scan-zone-deleted", "page": page}));
                }
            }
            Act::ContentBox(half) => {
                if delta == 0 {
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.manual_content_boxes.set(half, None)),
                        cx,
                    )
                }
            }
            Act::Edge(half, side) => {
                if delta == 0 {
                    return;
                }
                let Some(shown) = self.scan_current_preview() else {
                    return;
                };
                let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
                    return;
                };
                let options = self.scan_options(cx);
                let Some(area) = self.scan_box(shown, output, &options.page(page)) else {
                    return;
                };
                let moved = area.with_side(
                    side,
                    area.side(side) + NUDGE * f64::from(delta),
                    output.region,
                );
                self.scan_commit_box(half, moved, cx);
            }
            Act::ResetPage => {
                if delta == 0 {
                    let target = self.scan_scope_pages();
                    self.scan_edit(
                        |o| match &target {
                            None => {
                                o.page_override_defaults = PageOverride::default();
                                o.page_overrides.clear();
                            }
                            Some(pages) => o.reset_pages(pages.iter().copied()),
                        },
                        cx,
                    )
                }
            }
        }
        cx.notify();
    }

    /// Renders the Scan Cleanup Settings Panel (`ScanCleanupSettingsPanel.vue` parity) with
    /// Document and Page tabs backed by persistent GPUI controls from `crate::ui`.
    pub(super) fn scan_rail(
        &mut self,
        _rows: Vec<Row>,
        _focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let handles = self.ensure_scan_controls_ui(cx);
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = active.strings.clone();
        let s = |v: f32| px(v * scale);

        let options = self.scan_options(cx);
        let page = self.scan.page;
        let selected_pages = self.scan_selected_pages();
        let is_multi = selected_pages.len() >= 2;
        let has_page_overrides = match self.scan_scope_pages() {
            None => {
                !options.page_override_defaults.is_default() || !options.page_overrides.is_empty()
            }
            Some(pages) => pages.iter().any(|p| options.page_overrides.contains_key(p)),
        };

        let page_tab_label = if is_multi {
            fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            )
        } else {
            fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            )
        };

        let viewer_tab = cx.entity();
        let tab_bar = div()
            .relative()
            .flex()
            .flex_none()
            .items_stretch()
            .w_full()
            .min_h(s(tokens::SCAN_HEADER_HEIGHT))
            .px(s(tokens::SPACE_12XL))
            .border_b_1()
            .border_color(theme.border)
            .child(
                SegmentedControl::new(
                    "scan-settings-tabs",
                    strings.text("scanCleanup.settings.title").to_owned(),
                    vec![
                        SegmentOption::new(
                            SettingsTab::Document,
                            strings
                                .text("scanCleanup.settings.tabs.document")
                                .to_owned(),
                        ),
                        SegmentOption::new(SettingsTab::Page, page_tab_label),
                    ],
                    self.scan.settings_tab,
                )
                .tabs()
                .on_change(move |next, _, cx| {
                    viewer_tab.update(cx, |viewer, cx| {
                        if viewer.scan.settings_tab != next {
                            viewer.scan.settings_tab = next;
                            cx.notify();
                        }
                    });
                }),
            )
            // Fixed-position override indicator on the Page tab so toggling overrides never shifts tab widths.
            .when(has_page_overrides, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(s(14.0))
                        .right(s(tokens::SPACE_12XL + 4.0))
                        .size(s(6.0))
                        .rounded_full()
                        .bg(theme.primary),
                )
            });

        let body_content = match self.scan.settings_tab {
            SettingsTab::Document => {
                self.scan_document_tab(&options, &handles, &strings, theme, dark, scale, cx)
            }
            SettingsTab::Page => {
                self.scan_page_tab(&options, &handles, &strings, theme, dark, scale, cx)
            }
        };

        let scroll_body = div()
            .id("scan-settings-scroll")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&handles.scroll)
            .child(
                div()
                    .flex_none()
                    .px(s(tokens::SPACE_12XL + tokens::SPACE_3XL))
                    .py(s(tokens::SPACE_10XL))
                    .child(body_content),
            );
        let scroll_body = crate::ui::vertical_scrollbar(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(scroll_body),
            &handles.scroll,
        );

        div()
            .id("scan-settings")
            .debug_selector(|| "scan-settings".into())
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "scanCleanup.settings.title")))
            .flex()
            .flex_col()
            .bg(theme.chrome)
            .border_color(theme.border)
            .map(|el| {
                if self.scan.narrow {
                    el.flex_1()
                        .w_full()
                        .min_h(px(NARROW_SETTINGS_HEIGHT))
                        .border_t_1()
                } else {
                    el.flex_none()
                        .w(px(self.scan.settings_width))
                        .h_full()
                        .min_h_0()
                        .border_l_1()
                }
            })
            .child(tab_bar)
            .child(scroll_body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_document_tab(
        &self,
        options: &Options,
        handles: &ControlsHandles,
        strings: &Strings,
        theme: &Theme,
        dark: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let t = |key: &'static str| strings.text(key).to_owned();
        let dec_label = t("common.decrement");
        let inc_label = t("common.increment");
        let unit_mm = t("scanCleanup.margins.unit");
        let lossless = options.preserve_original_quality;
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let primary_fg: Hsla = rgba(palette.primary_fg).into();

        let shared = self.shared();
        let pages = shared
            .as_ref()
            .and_then(|shared| {
                let doc = shared.read(cx);
                doc.scan.current(doc.generation)
            })
            .map_or(&[][..], |records| records.pages.as_slice());
        let blank_page_count = pages.iter().filter(|page| page.blank()).count();

        let preview_output_mode = self
            .scan_current_preview()
            .and_then(|shown| shown.outputs.first().map(|o| o.mode));

        let stacked_rows = self.scan.narrow || self.scan.settings_width < 304.0;
        let has_doc_overrides = *options != Options::default();

        let matched_size_summary = options
            .match_page_size
            .then(|| {
                let sig = matched_size_signature(options);
                let review = self.shared().and_then(|shared| {
                    let doc = shared.read(cx);
                    self.scan
                        .preview_ui
                        .matched_size_review(doc.generation, &sig)
                        .cloned()
                        .or_else(|| {
                            doc.scan
                                .current(doc.generation)
                                .and_then(|r| r.matched_size_review_for(options))
                                .cloned()
                        })
                })?;
                matched_size_summary_from_review(&review, strings)
            })
            .flatten();

        // --- 1. Output group ---
        let output_info_body = div()
            .flex()
            .flex_col()
            .w(s(tokens::SCAN_DETAILS_WIDTH) - px(2.0))
            .when(self.scan.workspace_width > 0.0, |body| {
                body.max_w(px(self.scan.workspace_width) - s(2.0 * tokens::SPACE_3XL) - px(2.0))
            })
            .p(s(tokens::SPACE_12XL))
            .gap(s(tokens::SPACE_9XL))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(t("scanCleanup.rasterNotice")),
            )
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(t("scanCleanup.lossNotice")),
            );

        let info_pop = handles.output_info_popover.clone();
        let output_details_trigger = div()
            .id("scan-output-details-btn")
            .role(Role::Button)
            .aria_label(SharedString::from(t("scanCleanup.details")))
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(relative(tokens::LINE_HEIGHT_BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.primary)
            .keyboard_control(*theme)
            .cursor_pointer()
            .hover(|st| st.underline())
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| {
                info_pop.update(cx, |p, cx| p.toggle(window, cx));
            })
            .child(t("scanCleanup.details"));

        let output_note = if lossless {
            t("scanCleanup.output.losslessDisabledOptions")
        } else {
            t(output_description_key(options.output_mode))
        };

        let output_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_MD))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .child(t("scanCleanup.output.label")),
            )
            .child(select(
                &handles.doc_output,
                "scan-doc-output",
                t("scanCleanup.output.label"),
                cx,
            ))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(output_note),
            )
            .when(!lossless, |el| {
                el.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(s(tokens::SPACE_SM))
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.muted)
                        .child(
                            svg()
                                .path("ph:info")
                                .size(s(tokens::ICON_SIZE_XS))
                                .flex_none()
                                .mt(s(tokens::SPACE_2XS))
                                .text_color(theme.dimmed),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_baseline()
                                .flex_1()
                                .min_w_0()
                                .gap_x(s(tokens::SPACE_MD))
                                .child(div().whitespace_normal().child(t("scanCleanup.imageOnly")))
                                .child(
                                    popover(
                                        &handles.output_info_popover,
                                        "scan-output-info-popover",
                                        t("scanCleanup.details"),
                                        output_details_trigger,
                                        output_info_body,
                                        cx,
                                    )
                                    .side(PopoverSide::Bottom)
                                    .align(PopoverAlign::Center),
                                ),
                        ),
                )
            });

        // --- 2. Layout group ---
        // Native detection publishes the complete batch, so progress cannot hide this row early.
        let show_reading_order = show_reading_order(options, pages, self.scan_page_count());
        let doc_rotation = options.page_override_defaults.rotation_degrees;
        let viewer_doc_rot = cx.entity();
        let viewer_ro = cx.entity();
        let viewer_blank = cx.entity();
        let doc_rotation_options = [0u16, 90, 180, 270]
            .into_iter()
            .map(|deg| {
                SegmentOption::new(
                    deg,
                    fill(
                        strings.text("scanCleanup.settings.rotationDegrees"),
                        &[("value", deg.to_string())],
                    ),
                )
            })
            .collect();
        let doc_rotation_control = SegmentedControl::new(
            "scan-doc-rotation",
            t("scanCleanup.settings.rotation"),
            doc_rotation_options,
            doc_rotation,
        )
        .equal_widths(true)
        .on_change(move |deg, _, cx| {
            viewer_doc_rot.update(cx, |viewer, cx| {
                viewer.scan_edit(|o| o.edit_all_pages(|p| p.rotate_to(deg)), cx);
            });
        });

        let doc_rotation_row = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .w(relative(0.39))
                    .max_w(s(128.0))
                    .min_w_0()
                    .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .truncate()
                    .child(t("scanCleanup.settings.rotation")),
            )
            .child(div().flex_1().min_w(s(164.0)).child(doc_rotation_control));

        let layout_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_MD))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .child(t("scanCleanup.groups.layout")),
                    )
                    .child(select(
                        &handles.doc_layout,
                        "scan-doc-layout",
                        t("scanCleanup.layout.label"),
                        cx,
                    )),
            )
            .child(doc_rotation_row)
            .when(show_reading_order, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(tokens::SPACE_MD))
                        .child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(t("scanCleanup.layout.readingOrder")),
                        )
                        .child(
                            SegmentedControl::new(
                                "scan-doc-reading-order",
                                t("scanCleanup.layout.readingOrder"),
                                vec![
                                    SegmentOption::new(
                                        ReadingOrder::Ltr,
                                        t("scanCleanup.layout.leftToRight"),
                                    ),
                                    SegmentOption::new(
                                        ReadingOrder::Rtl,
                                        t("scanCleanup.layout.rightToLeft"),
                                    ),
                                ],
                                options.reading_order,
                            )
                            .equal_widths(true)
                            .on_change(move |order, _, cx| {
                                viewer_ro.update(cx, |viewer, cx| {
                                    viewer.scan_edit(|o| o.reading_order = order, cx);
                                });
                            }),
                        ),
                )
            })
            .when(!lossless, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(s(tokens::SPACE_MD))
                        .child(
                            Checkbox::new(
                                "scan-doc-skip-blank",
                                CheckboxState::from(options.skip_blank_pages),
                            )
                            .label(t("scanCleanup.crop.skipBlank"))
                            .on_change(move |checked, _, cx| {
                                viewer_blank.update(cx, |viewer, cx| {
                                    viewer.scan_edit(|o| o.skip_blank_pages = checked, cx);
                                });
                            }),
                        )
                        .when(blank_page_count > 0, |el| {
                            el.child(
                                div()
                                    .pl(s(tokens::CONTROL_ICON_SM + tokens::SPACE_3XL))
                                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                    .text_color(theme.muted)
                                    .whitespace_normal()
                                    .child(
                                        strings.count(
                                            "scanCleanup.crop.blankDetected",
                                            blank_page_count,
                                        ),
                                    ),
                            )
                        }),
                )
            });

        // --- 3. Crop and size group ---
        let viewer_crop = cx.entity();
        let viewer_match = cx.entity();
        let viewer_link = cx.entity();
        let viewer_place = cx.entity();
        let margins_linked = self.scan.margins_linked;

        let doc_margins_link_btn = IconButton::new(
            "scan-doc-margins-link",
            if margins_linked {
                "ph:link-simple"
            } else {
                "ph:link-simple-break"
            },
            t("scanCleanup.margins.link"),
        )
        .tooltip_text(t("scanCleanup.margins.linkTooltip"))
        .pressed(margins_linked)
        .size(s(tokens::CONTROL_HEIGHT_SM))
        .icon_size(s(tokens::ICON_SIZE_XS))
        .on_click(move |_, _, cx| {
            viewer_link.update(cx, |viewer, cx| {
                viewer.scan.margins_linked = !viewer.scan.margins_linked;
                cx.notify();
            });
        });

        let doc_margins_block: AnyElement = if margins_linked && !stacked_rows {
            div()
                .id("scan-doc-margins-group")
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_3XL))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .min_w_0()
                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .truncate()
                        .child(t("scanCleanup.margins.title")),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            number_field(
                                &handles.doc_margin_linked,
                                "scan-doc-margin-all",
                                t("scanCleanup.margins.all"),
                                dec_label.clone(),
                                inc_label.clone(),
                                cx,
                            )
                            .unit_suffix(unit_mm.clone())
                            .width(s(116.0)),
                        )
                        .child(doc_margins_link_btn),
                )
                .into_any_element()
        } else if margins_linked {
            div()
                .id("scan-doc-margins-group")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_MD))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(t("scanCleanup.margins.title")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div().flex_1().min_w_0().child(
                                number_field(
                                    &handles.doc_margin_linked,
                                    "scan-doc-margin-all",
                                    t("scanCleanup.margins.all"),
                                    dec_label.clone(),
                                    inc_label.clone(),
                                    cx,
                                )
                                .unit_suffix(unit_mm),
                            ),
                        )
                        .child(doc_margins_link_btn),
                )
                .into_any_element()
        } else {
            let make_side_cell = |entity: &Entity<NumberField>, id: &'static str, side: Side| {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(tokens::SPACE_3XS))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_CAPTION))
                            .text_color(theme.muted)
                            .child(t(side.margin_key())),
                    )
                    .child(
                        number_field(
                            entity,
                            id,
                            t(side.margin_key()),
                            dec_label.clone(),
                            inc_label.clone(),
                            cx,
                        )
                        .unit_suffix(unit_mm.clone()),
                    )
            };
            div()
                .id("scan-doc-margins-group")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_MD))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(t("scanCleanup.margins.title")),
                        )
                        .child(doc_margins_link_btn),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .gap(s(tokens::SPACE_SM))
                                .child(make_side_cell(
                                    &handles.doc_margin_top,
                                    "scan-doc-margin-top",
                                    Side::Top,
                                ))
                                .child(make_side_cell(
                                    &handles.doc_margin_bottom,
                                    "scan-doc-margin-bottom",
                                    Side::Bottom,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .gap(s(tokens::SPACE_SM))
                                .child(make_side_cell(
                                    &handles.doc_margin_left,
                                    "scan-doc-margin-left",
                                    Side::Left,
                                ))
                                .child(make_side_cell(
                                    &handles.doc_margin_right,
                                    "scan-doc-margin-right",
                                    Side::Right,
                                )),
                        ),
                )
                .into_any_element()
        };

        let mut crop_size_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .child(t("scanCleanup.groups.cropAndSize")),
            )
            .child(
                Checkbox::new("scan-doc-crop", CheckboxState::from(options.crop))
                    .label(t("scanCleanup.crop.label"))
                    .on_change(move |checked, _, cx| {
                        viewer_crop.update(cx, |viewer, cx| {
                            viewer.scan_edit(|o| o.crop = checked, cx);
                        });
                    }),
            )
            .child(doc_margins_block)
            .child(
                Checkbox::new(
                    "scan-doc-match-size",
                    CheckboxState::from(options.match_page_size),
                )
                .label(t("scanCleanup.pageSize.match"))
                .on_change(move |checked, _, cx| {
                    viewer_match.update(cx, |viewer, cx| {
                        viewer.scan_edit(|o| o.match_page_size = checked, cx);
                    });
                }),
            );

        if options.match_page_size {
            if let Some(summary) = matched_size_summary {
                let mut summary_el = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(s(tokens::SPACE_XS))
                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted);
                if let Some(dims) = summary.dimensions_text {
                    summary_el = summary_el.child(div().child(dims));
                }
                if !summary.drivers.is_empty() {
                    let mut drivers_row = div()
                        .flex()
                        .flex_wrap()
                        .items_baseline()
                        .gap_x(s(tokens::SPACE_SM))
                        .gap_y(s(tokens::SPACE_XS));
                    for (idx, driver) in summary.drivers.into_iter().enumerate() {
                        if idx > 0 {
                            drivers_row = drivers_row.child(div().child("·"));
                        }
                        let viewer_jump = cx.entity();
                        let target_page = driver.page;
                        let page_label = driver.page_label;
                        drivers_row = drivers_row.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_baseline()
                                .gap(s(tokens::SPACE_XS))
                                .child(div().child(driver.prefix))
                                .child(
                                    div()
                                        .id(("scan-matched-size-driver", idx))
                                        .role(Role::Button)
                                        .aria_label(SharedString::from(page_label.clone()))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary)
                                        .keyboard_control(*theme)
                                        .cursor_pointer()
                                        .hover(|st| st.underline())
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default()
                                        })
                                        .on_click(move |_, _, cx| {
                                            viewer_jump.update(cx, |viewer, cx| {
                                                viewer.scan_select_page(
                                                    target_page,
                                                    Modifiers::default(),
                                                    cx,
                                                );
                                            });
                                        })
                                        .child(page_label),
                                ),
                        );
                    }
                    summary_el = summary_el.child(drivers_row);
                }
                crop_size_section = crop_size_section.child(summary_el);
            }

            let choose_doc_placement: AlignmentCallback = Arc::new(move |alignment, _, cx| {
                viewer_place.update(cx, |viewer, cx| {
                    viewer.scan_edit(|o| o.page_alignment = alignment, cx);
                });
            });
            let ink_dewarp_hint =
                options.page_alignment == Alignment::Ink && options.auto_dewarp && !lossless;
            crop_size_section = crop_size_section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_MD))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(t("scanCleanup.settings.contentPlacement")),
                    )
                    .child(placement_picker(
                        &handles.doc_placement_popover,
                        "scan-doc-placement",
                        t("scanCleanup.settings.contentPlacement"),
                        Some(options.page_alignment),
                        false,
                        false,
                        choose_doc_placement,
                        strings,
                        theme,
                        dark,
                        scale,
                        cx,
                    ))
                    .when(ink_dewarp_hint, |el| {
                        el.child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_KICKER))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(t("scanCleanup.settings.inkNeedsContentBoxes")),
                        )
                    }),
            );
        }

        // --- 4. Footer: Advanced disclosure + conditional Reset to defaults ---
        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_10XL))
            .child(output_section)
            .child(layout_section)
            .child(crop_size_section);

        if !lossless || has_doc_overrides {
            let mut footer = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(tokens::SPACE_10XL))
                .border_t_1()
                .border_color(theme.border)
                .gap(s(tokens::SPACE_3XL));

            if !lossless {
                let shown_thickness = handles.live_thickness.unwrap_or(options.thickness);
                let non_default_count = usize::from(options.binarization != Binarization::Auto)
                    + usize::from(!options.normalize_illumination)
                    + usize::from(options.auto_dewarp)
                    + usize::from(options.despeckle_level != Despeckle::Normal)
                    + usize::from(options.thickness != 0);

                let viewer_adv = cx.entity();
                let viewer_illum = cx.entity();
                let viewer_dewarp = cx.entity();
                let viewer_dewarp_reset = cx.entity();

                let mut disclosure = Disclosure::new(
                    "scan-doc-advanced",
                    t("scanCleanup.advanced.title"),
                    self.scan.advanced_open,
                    move |open, _, cx| {
                        viewer_adv.update(cx, |viewer, cx| {
                            viewer.scan.advanced_open = open;
                            cx.notify();
                        });
                    },
                )
                .caret_side(CaretSide::Trailing);

                if !self.scan.advanced_open && non_default_count > 0 {
                    let badge_label = if options.thickness != 0 {
                        format_thickness(options.thickness)
                    } else {
                        non_default_count.to_string()
                    };
                    disclosure = disclosure.badge(
                        Badge::new(badge_label)
                            .tone(BadgeTone::Primary)
                            .variant(BadgeVariant::Subtle),
                    );
                }

                // Binarization
                disclosure = disclosure.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(tokens::SPACE_MD))
                        .child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(t("scanCleanup.advanced.binarization.label")),
                        )
                        .child(select(
                            &handles.doc_binarization,
                            "scan-doc-binarization",
                            t("scanCleanup.advanced.binarization.label"),
                            cx,
                        )),
                );

                // Stroke thickness / B&W threshold slider
                let bw_note = match preview_output_mode {
                    Some(OutputMode::Grayscale) => Some(fill(
                        strings.text("scanCleanup.advanced.bwThreshold.previewUnaffected"),
                        &[("mode", t("scanCleanup.output.grayscale"))],
                    )),
                    Some(OutputMode::Color) => Some(fill(
                        strings.text("scanCleanup.advanced.bwThreshold.previewUnaffected"),
                        &[("mode", t("scanCleanup.output.color"))],
                    )),
                    _ => None,
                };
                disclosure = disclosure.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(tokens::SPACE_MD))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .w_full()
                                .child(
                                    div()
                                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child(t("scanCleanup.advanced.bwThreshold.label")),
                                )
                                .child(
                                    div()
                                        .font(font(tokens::FONT_MONO[0]))
                                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if shown_thickness != 0 {
                                            theme.primary
                                        } else {
                                            theme.muted
                                        })
                                        .child(format_thickness(shown_thickness)),
                                ),
                        )
                        .child(slider(
                            &handles.thickness_slider,
                            t("scanCleanup.advanced.bwThreshold.label"),
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .w_full()
                                .text_size(s(tokens::TEXT_SIZE_CAPTION))
                                .text_color(theme.dimmed)
                                .child(t("scanCleanup.advanced.bwThreshold.lessInk"))
                                .child(div().font(font(tokens::FONT_MONO[0])).child("0"))
                                .child(t("scanCleanup.advanced.bwThreshold.moreInk")),
                        )
                        .when_some(bw_note, |el, note| {
                            el.child(
                                div()
                                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                    .text_color(theme.muted)
                                    .whitespace_normal()
                                    .child(note),
                            )
                        }),
                );

                // Despeckle
                disclosure = disclosure.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(tokens::SPACE_MD))
                        .child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(t("scanCleanup.advanced.despeckle.label")),
                        )
                        .child(select(
                            &handles.doc_despeckle,
                            "scan-doc-despeckle",
                            t("scanCleanup.advanced.despeckle.label"),
                            cx,
                        )),
                );

                // Normalize illumination
                disclosure = disclosure.child(
                    Checkbox::new(
                        "scan-doc-illumination",
                        CheckboxState::from(options.normalize_illumination),
                    )
                    .label(t("scanCleanup.advanced.normalizeIllumination"))
                    .on_change(move |checked, _, cx| {
                        viewer_illum.update(cx, |viewer, cx| {
                            viewer.scan_edit(|o| o.normalize_illumination = checked, cx);
                        });
                    }),
                );

                // Auto dewarp + optional dewarp depth
                disclosure = disclosure.child(
                    Checkbox::new("scan-doc-dewarp", CheckboxState::from(options.auto_dewarp))
                        .label(t("scanCleanup.advanced.autoDewarp"))
                        .on_change(move |checked, _, cx| {
                            viewer_dewarp.update(cx, |viewer, cx| {
                                viewer.scan_edit(|o| o.auto_dewarp = checked, cx);
                            });
                        }),
                );

                if options.auto_dewarp {
                    let depth_state = match options.auto_dewarp_depth {
                        None => AutoValueState::Auto,
                        Some(depth) => AutoValueState::Manual(format!("{depth:.1}")),
                    };
                    let depth_entry = number_field(
                        &handles.doc_dewarp_depth,
                        "scan-doc-dewarp-depth",
                        t("scanCleanup.advanced.autoDewarpDepth"),
                        dec_label.clone(),
                        inc_label.clone(),
                        cx,
                    )
                    .placeholder(t("scanCleanup.advanced.autoDewarpDepthAutomatic"))
                    .compact()
                    .into_any_element();
                    disclosure = disclosure.child(auto_value_row(
                        "scan-doc-dewarp-depth",
                        t("scanCleanup.advanced.autoDewarpDepth"),
                        depth_state,
                        Some(depth_entry),
                        Box::new(move |_, _, cx| {
                            viewer_dewarp_reset.update(cx, |viewer, cx| {
                                viewer.scan_edit(|o| o.auto_dewarp_depth = None, cx);
                            });
                        }),
                        strings,
                        theme,
                        scale,
                    ));
                }

                footer = footer.child(disclosure);
            }

            if has_doc_overrides {
                let pop_reset = handles.reset_doc_popover.clone();
                let pop_cancel = handles.reset_doc_popover.clone();
                let pop_confirm = handles.reset_doc_popover.clone();
                let viewer_reset = cx.entity();

                let reset_trigger = panel_action_button(
                    "scan-doc-reset-btn",
                    None,
                    t("scanCleanup.settingsBadges.reset"),
                    Some("ph:arrow-u-up-left"),
                    None,
                    theme.chrome,
                    theme.hover,
                    theme.text,
                    theme.strong_border,
                    false,
                    move |_, window, cx| {
                        pop_reset.update(cx, |p, cx| p.toggle(window, cx));
                    },
                    theme,
                    scale,
                );

                let reset_confirm_body = div()
                    .flex()
                    .flex_col()
                    .w(s(tokens::SCAN_RESET_CONFIRMATION_WIDTH))
                    .p(s(tokens::SPACE_9XL))
                    .gap(s(tokens::SPACE_3XL))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .whitespace_normal()
                            .child(t("scanCleanup.settings.resetDocument.confirm")),
                    )
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_KICKER))
                            .line_height(relative(tokens::LINE_HEIGHT_BODY))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(t("scanCleanup.settings.resetDocument.body")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(s(tokens::SPACE_SM))
                            .child(
                                div()
                                    .id("scan-doc-reset-cancel")
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(t("common.cancel")))
                                    .px(s(tokens::SPACE_6XL))
                                    .py(s(tokens::SPACE_SM))
                                    .rounded(s(tokens::CONTROL_RADIUS))
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .keyboard_control(*theme)
                                    .cursor_pointer()
                                    .hover({
                                        let hover = theme.hover;
                                        move |st| st.bg(hover)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(move |_, window, cx| {
                                        pop_cancel.update(cx, |p, cx| p.close(true, window, cx));
                                    })
                                    .child(t("common.cancel")),
                            )
                            .child(
                                div()
                                    .id("scan-doc-reset-confirm")
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(t(
                                        "scanCleanup.pages.resetAction",
                                    )))
                                    .px(s(tokens::SPACE_6XL))
                                    .py(s(tokens::SPACE_SM))
                                    .rounded(s(tokens::CONTROL_RADIUS))
                                    .border_1()
                                    .border_color(theme.error)
                                    .bg(theme.error)
                                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(primary_fg)
                                    .keyboard_control(*theme)
                                    .cursor_pointer()
                                    .hover({
                                        let err_hover = theme.error.opacity(0.88);
                                        move |st| st.bg(err_hover)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(move |_, window, cx| {
                                        viewer_reset.update(cx, |viewer, cx| {
                                            viewer.scan_edit(|o| *o = Options::default(), cx);
                                        });
                                        pop_confirm.update(cx, |p, cx| p.close(true, window, cx));
                                    })
                                    .child(t("scanCleanup.pages.resetAction")),
                            ),
                    );

                footer = footer.child(
                    popover(
                        &handles.reset_doc_popover,
                        "scan-doc-reset-popover",
                        t("scanCleanup.settings.resetDocument.confirm"),
                        reset_trigger,
                        reset_confirm_body,
                        cx,
                    )
                    .side(PopoverSide::Top)
                    .align(PopoverAlign::Center),
                );
            }

            root = root.child(footer);
        }

        root.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_page_tab(
        &self,
        options: &Options,
        handles: &ControlsHandles,
        strings: &Strings,
        theme: &Theme,
        dark: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let t = |key: &'static str| strings.text(key).to_owned();
        let dec_label = t("common.decrement");
        let inc_label = t("common.increment");
        let unit_mm = t("scanCleanup.margins.unit");
        let mixed_label = t("scanCleanup.settings.mixed");
        let lossless = options.preserve_original_quality;

        let page = self.scan.page;
        let page_override = options.page(page);
        let selected_pages = self.scan_selected_pages();
        let is_multi = selected_pages.len() >= 2;
        let scope_overrides = self.scan_scope_overrides(options);
        let defaults = &options.page_override_defaults;

        let (current_record, current_size, size_acked, run_active) =
            if let Some(shared) = self.shared() {
                let doc = shared.read(cx);
                let review = &doc.scan;
                let records = review.current(doc.generation);
                let record = records.and_then(|r| r.page(page)).cloned();
                let sig = matched_size_signature(options);
                let size = options
                    .match_page_size
                    .then(|| {
                        self.scan
                            .preview_ui
                            .matched_size_review(doc.generation, &sig)
                            .and_then(|rev| rev.entry_for(page))
                            .filter(|entry| {
                                !page_override.excluded
                                    && page_override.manual_content_boxes.get(entry.half).is_none()
                            })
                            .or_else(|| records.and_then(|r| r.size_review_for(page, options)))
                            .cloned()
                    })
                    .flatten();
                let acked = review.acknowledged_size_pages.contains(&page);
                let running = review.run.is_some() || review.has_queued_run();
                (record, size, acked, running)
            } else {
                (None, None, false, false)
            };

        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_10XL));

        // --- 1. Multi-page banner ---
        if is_multi {
            let banner_text = fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            );
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .px(s(tokens::SPACE_6XL))
                    .py(s(tokens::SPACE_SM))
                    .rounded(s(tokens::RADIUS_MD))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.accent_soft)
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.strong)
                            .child(banner_text),
                    )
                    .child(
                        Badge::new(t("scanCleanup.settings.override"))
                            .tone(BadgeTone::Primary)
                            .variant(BadgeVariant::Subtle),
                    ),
            );
        }

        // --- 2. Page Findings (ScanCleanupPageFindings) ---
        if !is_multi {
            let current_findings = findings::page_findings(
                current_record.as_ref(),
                &page_override,
                current_size.as_ref(),
                size_acked,
            );
            if !current_findings.is_empty() {
                root = root.child(self.scan_findings_card(
                    &current_findings,
                    current_record.as_ref(),
                    current_size.as_ref(),
                    strings,
                    theme,
                    dark,
                    scale,
                    cx,
                ));
            }
        }

        let stacked_rows = is_multi || self.scan.narrow || self.scan.settings_width < 304.0;

        // --- 3. Output override (matches Stable order: Output -> Layout -> Crop and size) ---
        if !lossless {
            let output_scope =
                resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override));
            let output_mixed = matches!(output_scope, ScopeValue::Mixed);
            let output_overridden = scope_overrides
                .iter()
                .any(|p| p.output_mode_override != defaults.output_mode_override);
            let default_output = defaults.output_mode_override;
            let viewer_out_reset = cx.entity();

            let show_auto_output_note =
                !output_mixed && page_override.output_mode_override.is_none();
            let page_auto_output_note = (!is_multi && options.output_mode == OutputMode::Auto)
                .then(|| {
                    current_record.as_ref().and_then(|rec| {
                        let rec_mode = rec.recommended?;
                        let mode_label = t(output_key(rec_mode));
                        match rec.reason.as_deref().and_then(mode_reason_key) {
                            Some(reason_key) => Some(format!("{mode_label} · {}", t(reason_key))),
                            None => Some(mode_label),
                        }
                    })
                })
                .flatten();

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(s(tokens::SPACE_MD))
                    .child(setting_label(
                        "scan-page-output",
                        t("scanCleanup.output.label"),
                        true,
                        output_overridden,
                        output_mixed,
                        true,
                        Some(Box::new(move |_, _, cx| {
                            viewer_out_reset.update(cx, |viewer, cx| {
                                viewer.scan_edit_scope(
                                    |p| p.output_mode_override = default_output,
                                    cx,
                                );
                            });
                        })),
                        strings,
                        theme,
                        scale,
                    ))
                    .child(
                        select(
                            &handles.page_output,
                            "scan-page-output-select",
                            t("scanCleanup.output.pageLabel"),
                            cx,
                        )
                        .wrap_trigger_label()
                        .placeholder(mixed_label.clone()),
                    )
                    .when_some(page_auto_output_note, |el, note| {
                        el.child(
                            div()
                                .when(!show_auto_output_note, |el| el.invisible())
                                .text_size(s(tokens::TEXT_SIZE_KICKER))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(note),
                        )
                    }),
            );
        }

        // --- 4. Layout section (Layout select + Rotation inline row + Deskew angle) ---
        let layout_scope = resolve_mixed(scope_overrides.iter().map(|p| p.layout_override));
        let layout_mixed = matches!(layout_scope, ScopeValue::Mixed);
        let layout_overridden = scope_overrides
            .iter()
            .any(|p| p.layout_override != defaults.layout_override);
        let default_layout = defaults.layout_override;
        let viewer_layout_reset = cx.entity();

        let rotation_scope = resolve_mixed(scope_overrides.iter().map(|p| p.rotation_degrees));
        let rotation_mixed = matches!(rotation_scope, ScopeValue::Mixed);
        let rotation_selected = match rotation_scope {
            ScopeValue::Uniform(deg) => Some(deg),
            ScopeValue::Mixed | ScopeValue::Empty => None,
        };
        let rotation_overridden = scope_overrides
            .iter()
            .any(|p| p.rotation_degrees != defaults.rotation_degrees);
        let default_rotation = defaults.rotation_degrees;
        let viewer_rot = cx.entity();
        let viewer_rot_reset = cx.entity();

        let rotation_options = [0u16, 90, 180, 270]
            .into_iter()
            .map(|deg| {
                SegmentOption::new(
                    Some(deg),
                    fill(
                        strings.text("scanCleanup.settings.rotationDegrees"),
                        &[("value", deg.to_string())],
                    ),
                )
            })
            .collect();
        let page_rotation_label = setting_label(
            "scan-page-rotation",
            t("scanCleanup.settings.rotation"),
            false,
            rotation_overridden,
            rotation_mixed,
            true,
            Some(Box::new(move |_, _, cx| {
                viewer_rot_reset.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(|p| p.rotate_to(default_rotation), cx);
                });
            })),
            strings,
            theme,
            scale,
        );
        let page_rotation_seg = SegmentedControl::new(
            "scan-page-rotation-seg",
            t("scanCleanup.settings.rotation"),
            rotation_options,
            rotation_selected,
        )
        .equal_widths(true)
        .on_change(move |next, _, cx| {
            if let Some(deg) = next {
                viewer_rot.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(|p| p.rotate_to(deg), cx);
                });
            }
        });
        let page_rotation_row = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .min_w_0()
                    .w(relative(0.39))
                    .max_w(s(128.0))
                    .child(page_rotation_label),
            )
            .child(div().flex_1().min_w(s(164.0)).child(page_rotation_seg));

        let mut layout_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .when(!lossless, |el| {
                el.pt(s(tokens::SPACE_10XL))
                    .border_t_1()
                    .border_color(theme.border)
            })
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_MD))
                    .child(setting_label(
                        "scan-page-layout",
                        t("scanCleanup.groups.layout"),
                        true,
                        layout_overridden,
                        layout_mixed,
                        true,
                        Some(Box::new(move |_, _, cx| {
                            viewer_layout_reset.update(cx, |viewer, cx| {
                                viewer.scan_edit_scope(|p| p.layout_override = default_layout, cx);
                            });
                        })),
                        strings,
                        theme,
                        scale,
                    ))
                    .child(
                        select(
                            &handles.page_layout,
                            "scan-page-layout-select",
                            t("scanCleanup.layout.label"),
                            cx,
                        )
                        .placeholder(mixed_label.clone()),
                    ),
            )
            .child(page_rotation_row);

        if !lossless {
            let skew_scope = resolve_mixed(scope_overrides.iter().map(|p| p.manual_skew_degrees));
            let skew_mixed = matches!(skew_scope, ScopeValue::Mixed);
            let skew_state = match skew_scope {
                ScopeValue::Uniform(None) => AutoValueState::Auto,
                ScopeValue::Uniform(Some(deg)) => AutoValueState::Manual(format!("{deg:+.1}°")),
                ScopeValue::Mixed | ScopeValue::Empty => AutoValueState::Mixed,
            };
            let viewer_skew_reset = cx.entity();
            let skew_entry = number_field(
                &handles.page_skew,
                "scan-page-skew",
                t("scanCleanup.settings.manualSkew"),
                dec_label.clone(),
                inc_label.clone(),
                cx,
            )
            .placeholder(if skew_mixed {
                mixed_label.clone()
            } else {
                String::new()
            })
            .decrement_disabled(skew_mixed)
            .increment_disabled(skew_mixed)
            .into_any_element();

            layout_section = layout_section.child(auto_value_row(
                "scan-page-skew",
                t("scanCleanup.settings.manualSkew"),
                skew_state,
                Some(skew_entry),
                Box::new(move |_, _, cx| {
                    viewer_skew_reset.update(cx, |viewer, cx| {
                        viewer.scan_edit_scope(|p| p.manual_skew_degrees = None, cx);
                    });
                }),
                strings,
                theme,
                scale,
            ));
        }

        root = root.child(layout_section);

        // --- 5. Crop and size section (Margins + Content placement) ---
        let margins_scope = resolve_mixed(
            scope_overrides
                .iter()
                .map(|p| p.margins_mm.unwrap_or(options.margins_mm)),
        );
        let margins_mixed = matches!(margins_scope, ScopeValue::Mixed);
        let margins_overridden = scope_overrides.iter().any(|p| p.margins_mm.is_some());
        let viewer_m_reset = cx.entity();
        let viewer_m_link = cx.entity();
        let margins_linked = self.scan.margins_linked;

        let page_margins_label = setting_label(
            "scan-page-margins",
            t("scanCleanup.margins.title"),
            false,
            margins_overridden,
            margins_mixed,
            true,
            Some(Box::new(move |_, _, cx| {
                viewer_m_reset.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(|p| p.margins_mm = None, cx);
                });
            })),
            strings,
            theme,
            scale,
        );
        let page_margins_link_btn = IconButton::new(
            "scan-page-margins-link",
            if margins_linked {
                "ph:link-simple"
            } else {
                "ph:link-simple-break"
            },
            t("scanCleanup.margins.link"),
        )
        .tooltip_text(t("scanCleanup.margins.linkTooltip"))
        .pressed(margins_linked)
        .size(s(tokens::CONTROL_HEIGHT_SM))
        .icon_size(s(tokens::ICON_SIZE_XS))
        .on_click(move |_, _, cx| {
            viewer_m_link.update(cx, |viewer, cx| {
                viewer.scan.margins_linked = !viewer.scan.margins_linked;
                cx.notify();
            });
        });

        let page_margins_block: AnyElement = if margins_linked && !stacked_rows {
            div()
                .id("scan-page-margins-group")
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_3XL))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(div().flex_1().min_w_0().child(page_margins_label))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            number_field(
                                &handles.page_margin_linked,
                                "scan-page-margin-all",
                                t("scanCleanup.margins.all"),
                                dec_label.clone(),
                                inc_label.clone(),
                                cx,
                            )
                            .unit_suffix(unit_mm.clone())
                            .width(s(116.0)),
                        )
                        .child(page_margins_link_btn),
                )
                .into_any_element()
        } else if margins_linked {
            div()
                .id("scan-page-margins-group")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_MD))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(page_margins_label)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .min_w_0()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div().flex_1().min_w_0().child(
                                number_field(
                                    &handles.page_margin_linked,
                                    "scan-page-margin-all",
                                    t("scanCleanup.margins.all"),
                                    dec_label.clone(),
                                    inc_label.clone(),
                                    cx,
                                )
                                .unit_suffix(unit_mm),
                            ),
                        )
                        .child(page_margins_link_btn),
                )
                .into_any_element()
        } else {
            let make_side_cell = |entity: &Entity<NumberField>, id: &'static str, side: Side| {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(tokens::SPACE_3XS))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_CAPTION))
                            .text_color(theme.muted)
                            .child(t(side.margin_key())),
                    )
                    .child(
                        number_field(
                            entity,
                            id,
                            t(side.margin_key()),
                            dec_label.clone(),
                            inc_label.clone(),
                            cx,
                        )
                        .unit_suffix(unit_mm.clone()),
                    )
            };
            div()
                .id("scan-page-margins-group")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_MD))
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .child(div().flex_1().min_w_0().child(page_margins_label))
                        .child(page_margins_link_btn),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .gap(s(tokens::SPACE_SM))
                                .child(make_side_cell(
                                    &handles.page_margin_top,
                                    "scan-page-margin-top",
                                    Side::Top,
                                ))
                                .child(make_side_cell(
                                    &handles.page_margin_bottom,
                                    "scan-page-margin-bottom",
                                    Side::Bottom,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .gap(s(tokens::SPACE_SM))
                                .child(make_side_cell(
                                    &handles.page_margin_left,
                                    "scan-page-margin-left",
                                    Side::Left,
                                ))
                                .child(make_side_cell(
                                    &handles.page_margin_right,
                                    "scan-page-margin-right",
                                    Side::Right,
                                )),
                        ),
                )
                .into_any_element()
        };

        let mut crop_size_section = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .child(t("scanCleanup.groups.cropAndSize")),
            )
            .child(page_margins_block);

        if options.match_page_size {
            let placement_halves: Vec<Half> = self
                .scan_current_preview()
                .filter(|shown| !shown.outputs.is_empty())
                .map(|shown| shown.outputs.iter().map(|o| o.half).collect())
                .unwrap_or_else(|| vec![Half::Full]);
            let effective_scope = resolve_mixed(scope_overrides.iter().flat_map(|p| {
                placement_halves.iter().map(|&half| {
                    p.placement_overrides
                        .get(half)
                        .copied()
                        .unwrap_or(options.page_alignment)
                })
            }));
            let p_mixed = matches!(effective_scope, ScopeValue::Mixed);
            let p_selected = match effective_scope {
                ScopeValue::Uniform(a) => Some(a),
                ScopeValue::Mixed | ScopeValue::Empty => None,
            };
            let p_overridden = scope_overrides.iter().any(|p| {
                placement_halves
                    .iter()
                    .any(|&half| p.placement_overrides.get(half).is_some())
            });
            let label = t("scanCleanup.settings.contentPlacement");
            let id_prefix = "scan-page-place-full";
            let halves_reset = placement_halves.clone();
            let halves_choose = placement_halves;
            let viewer_p_reset = cx.entity();
            let viewer_p_choose = cx.entity();
            let choose_cb: AlignmentCallback = Arc::new(move |alignment, _, cx| {
                let halves = halves_choose.clone();
                viewer_p_choose.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(
                        |p| {
                            for &half in &halves {
                                p.placement_overrides.set(half, Some(alignment));
                            }
                        },
                        cx,
                    );
                });
            });
            let pop = handles.page_placement_popover.clone();
            let ink_dewarp_hint =
                !p_mixed && p_selected == Some(Alignment::Ink) && options.auto_dewarp && !lossless;

            crop_size_section = crop_size_section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_MD))
                    .child(setting_label(
                        id_prefix,
                        label.clone(),
                        false,
                        p_overridden,
                        p_mixed,
                        true,
                        Some(Box::new(move |_, _, cx| {
                            let halves = halves_reset.clone();
                            viewer_p_reset.update(cx, |viewer, cx| {
                                viewer.scan_edit_scope(
                                    |p| {
                                        for &half in &halves {
                                            p.placement_overrides.set(half, None);
                                        }
                                    },
                                    cx,
                                );
                            });
                        })),
                        strings,
                        theme,
                        scale,
                    ))
                    .child(placement_picker(
                        &pop, id_prefix, label, p_selected, p_mixed, false, choose_cb, strings,
                        theme, dark, scale, cx,
                    ))
                    .when(ink_dewarp_hint, |el| {
                        el.child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_KICKER))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(t("scanCleanup.settings.inkNeedsContentBoxes")),
                        )
                    }),
            );
        }

        root = root.child(crop_size_section);

        // --- 6. Manual overrides section (split / content boxes) ---
        let split_scope = resolve_mixed(scope_overrides.iter().map(|p| p.manual_split));
        let split_state = match split_scope {
            ScopeValue::Uniform(None) => None,
            ScopeValue::Uniform(Some(split)) => Some(AutoValueState::Manual(format!(
                "{:.1}%",
                split.x_normalized * 100.0
            ))),
            ScopeValue::Mixed => Some(AutoValueState::Mixed),
            ScopeValue::Empty => None,
        };
        let any_manual_crop = scope_overrides
            .iter()
            .any(|p| !p.manual_content_boxes.is_empty());

        if split_state.is_some() || any_manual_crop {
            let mut manual_section = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(tokens::SPACE_10XL))
                .border_t_1()
                .border_color(theme.border)
                .gap(s(tokens::SPACE_3XL));
            if let Some(state) = split_state {
                let viewer_split_reset = cx.entity();
                manual_section = manual_section.child(auto_value_row(
                    "scan-page-split",
                    t("scanCleanup.settings.manualSplit"),
                    state,
                    None,
                    Box::new(move |_, _, cx| {
                        viewer_split_reset.update(cx, |viewer, cx| {
                            viewer.scan_edit_scope(|p| p.manual_split = None, cx);
                        });
                    }),
                    strings,
                    theme,
                    scale,
                ));
            }
            if any_manual_crop {
                let all_manual = scope_overrides
                    .iter()
                    .all(|p| !p.manual_content_boxes.is_empty());
                let crop_state = if all_manual {
                    AutoValueState::Manual(t("scanCleanup.settings.manual"))
                } else {
                    AutoValueState::Mixed
                };
                let viewer_crop_reset = cx.entity();
                manual_section = manual_section.child(auto_value_row(
                    "scan-page-manual-crop",
                    t("scanCleanup.settings.contentBox"),
                    crop_state,
                    None,
                    Box::new(move |_, _, cx| {
                        viewer_crop_reset.update(cx, |viewer, cx| {
                            viewer.scan_edit_scope(
                                |p| p.manual_content_boxes = Default::default(),
                                cx,
                            );
                        });
                    }),
                    strings,
                    theme,
                    scale,
                ));
            }
            root = root.child(manual_section);
        }

        // --- 11. Page footer actions ---
        let pop_apply = handles.apply_scope_popover.clone();
        let apply_trigger = panel_action_button(
            "scan-page-apply-scope-btn",
            None,
            t("scanCleanup.settings.applyThisPageTo"),
            None,
            Some("ph:caret-down"),
            theme.chrome,
            theme.hover,
            theme.text,
            theme.strong_border,
            false,
            move |_, window, cx| {
                pop_apply.update(cx, |p, cx| p.toggle(window, cx));
            },
            theme,
            scale,
        );

        let mut apply_menu = div()
            .flex()
            .flex_col()
            .min_w(s(200.0))
            .p(s(tokens::SPACE_SM))
            .gap(s(tokens::SPACE_3XS))
            .child(
                div()
                    .px(s(tokens::SPACE_3XL))
                    .py(s(tokens::SPACE_XS))
                    .text_size(s(tokens::TEXT_SIZE_CAPTION))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.dimmed)
                    .child(t("scanCleanup.settings.applyScopes.menuLabel")),
            );

        for (scope_idx, &scope) in CopyScope::ALL.iter().enumerate() {
            let item_disabled = scope == CopyScope::Selected && !is_multi;
            let viewer_copy = cx.entity();
            let pop_item = handles.apply_scope_popover.clone();
            let hover_bg = theme.accent_soft;
            apply_menu = apply_menu.child(
                div()
                    .id(("scan-apply-scope-item", scope_idx))
                    .role(Role::MenuItem)
                    .aria_label(SharedString::from(t(copy_scope_key(scope))))
                    .flex()
                    .items_center()
                    .w_full()
                    .min_h(s(tokens::CONTROL_HEIGHT_SM))
                    .px(s(tokens::SPACE_3XL))
                    .py(s(tokens::SPACE_SM))
                    .rounded(s(tokens::RADIUS_XS))
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .text_color(if item_disabled {
                        theme.muted
                    } else {
                        theme.text
                    })
                    .when(item_disabled, |el| {
                        el.opacity(tokens::OPACITY_DISABLED)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    })
                    .when(!item_disabled, |el| {
                        el.keyboard_control(*theme)
                            .cursor_pointer()
                            .hover(move |st| st.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_click(move |_, window, cx| {
                                viewer_copy.update(cx, |viewer, cx| {
                                    let total = viewer.scan_page_count();
                                    let selected = viewer.scan_selected_pages();
                                    let leader = viewer.scan.page;
                                    viewer.scan_edit(
                                        |o| o.copy_page_to_scope(leader, total, &selected, scope),
                                        cx,
                                    );
                                    viewer.record(json!({
                                        "event": "scan-copy-scope",
                                        "page": leader,
                                        "scope": format!("{scope:?}"),
                                    }));
                                });
                                pop_item.update(cx, |p, cx| p.close(true, window, cx));
                            })
                    })
                    .child(t(copy_scope_key(scope))),
            );
        }

        let clean_pages_label = if is_multi {
            fill(
                strings.text("scanCleanup.cleanUpPages"),
                &[("count", selected_pages.len().to_string())],
            )
        } else {
            let target_page = selected_pages.first().copied().unwrap_or(page);
            fill(
                strings.text("scanCleanup.cleanUpPage"),
                &[("page", target_page.to_string())],
            )
        };
        let all_selected_excluded = selected_pages.iter().all(|&p| options.page(p).excluded);
        let can_clean_selection = !run_active && !all_selected_excluded;
        let viewer_clean = cx.entity();

        let (reset_page_label, reset_page_enabled) = match self.scan_scope_pages() {
            None => (
                t("scanCleanup.settings.resetPage"),
                !options.page_override_defaults.is_default() || !options.page_overrides.is_empty(),
            ),
            Some(pages) if pages.len() >= 2 => (
                fill(
                    strings.text("scanCleanup.settings.resetPages"),
                    &[("count", pages.len().to_string())],
                ),
                pages.iter().any(|p| options.page_overrides.contains_key(p)),
            ),
            Some(_) => (
                t("scanCleanup.settings.resetPage"),
                options.page_overrides.contains_key(&page),
            ),
        };
        let viewer_reset_page = cx.entity();

        let mut footer = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .gap(s(tokens::SPACE_3XL))
            .child(
                popover(
                    &handles.apply_scope_popover,
                    "scan-page-apply-scope-popover",
                    t("scanCleanup.settings.applyThisPageTo"),
                    apply_trigger,
                    apply_menu,
                    cx,
                )
                .side(PopoverSide::Bottom)
                .align(PopoverAlign::End),
            )
            .child(panel_action_button(
                "scan-page-cleanup",
                Some("scan-cleanuppage"),
                clean_pages_label,
                Some("ph:play"),
                None,
                theme.accent_soft,
                theme.selected,
                theme.primary,
                gpui::transparent_black(),
                !can_clean_selection,
                move |_, window, cx| {
                    viewer_clean.update(cx, |viewer, cx| {
                        viewer.scan_apply(Act::CleanUpPage, 0, window, cx);
                    });
                },
                theme,
                scale,
            ))
            .when(reset_page_enabled, |el| {
                el.child(panel_action_button(
                    "scan-page-reset-overrides",
                    None,
                    reset_page_label,
                    Some("ph:arrow-u-up-left"),
                    None,
                    gpui::transparent_black(),
                    theme.hover,
                    theme.text,
                    gpui::transparent_black(),
                    false,
                    move |_, window, cx| {
                        viewer_reset_page.update(cx, |viewer, cx| {
                            viewer.scan_apply(Act::ResetPage, 0, window, cx);
                        });
                    },
                    theme,
                    scale,
                ))
            });

        // --- 12. Technical details disclosure ---
        if !is_multi && let Some(record) = current_record.as_ref() {
            footer = footer.child(self.scan_technical_details(record, strings, theme, scale, cx));
        }

        root = root.child(footer);
        root.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_findings_card(
        &self,
        current_findings: &[findings::Finding],
        record: Option<&PageRecord>,
        size_review: Option<&MatchedSizeEntry>,
        strings: &Strings,
        theme: &Theme,
        dark: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let amber: Hsla = rgba(palette.warning).into();

        let mut card = div()
            .id("scan-page-findings-card")
            .role(Role::Status)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .p(s(tokens::SPACE_6XL))
            .gap(s(tokens::SPACE_3XL))
            .rounded(s(tokens::RADIUS_MD))
            .border_1()
            .border_color(amber.opacity(0.45))
            .bg(amber.opacity(0.10));

        for (idx, &finding) in current_findings.iter().enumerate() {
            let title = strings
                .text(findings::summary_key(finding, size_review))
                .to_owned();
            let body = findings::hint_text(finding, record, size_review, strings);
            let answers = findings::answers(finding, record, size_review);

            let mut actions_row = div().flex().flex_wrap().gap(s(tokens::SPACE_SM));
            for (a_idx, answer) in answers.into_iter().enumerate() {
                let label = strings
                    .text(findings::answer_label_key(answer, record, size_review))
                    .to_owned();
                let viewer_ans = cx.entity();
                let hover_bg = theme.hover;
                actions_row = actions_row.child(
                    div()
                        .id(SharedString::from(format!(
                            "scan-finding-answer-{idx}-{a_idx}"
                        )))
                        .role(Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .px(s(tokens::SPACE_3XL))
                        .py(s(tokens::SPACE_XS))
                        .rounded(s(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.strong_border)
                        .bg(theme.chrome)
                        .text_size(s(tokens::TEXT_SIZE_CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .keyboard_control(*theme)
                        .cursor_pointer()
                        .hover(move |st| st.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(move |_, window, cx| {
                            viewer_ans.update(cx, |viewer, cx| {
                                viewer.scan_apply(Act::FindingAction(answer), 0, window, cx);
                            });
                        })
                        .child(label),
                );
            }

            let entry = div()
                .flex()
                .flex_col()
                .gap(s(tokens::SPACE_SM))
                .when(idx > 0, |el| {
                    el.pt(s(tokens::SPACE_3XL))
                        .border_t_1()
                        .border_color(amber.opacity(0.25))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            svg()
                                .path("ph:warning")
                                .size(s(tokens::ICON_SIZE_XS))
                                .flex_none()
                                .text_color(amber),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.strong)
                                .whitespace_normal()
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(body),
                )
                .child(actions_row);

            card = card.child(entry);
        }

        card.into_any_element()
    }

    fn scan_technical_details(
        &self,
        record: &PageRecord,
        strings: &Strings,
        theme: &Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let t = |key: &'static str| strings.text(key).to_owned();

        let viewer_tech = cx.entity();
        let mut disclosure = Disclosure::new(
            "scan-page-technical-details",
            t("scanCleanup.pages.technicalDetails"),
            self.scan.technical_details_open,
            move |open, _, cx| {
                viewer_tech.update(cx, |viewer, cx| {
                    viewer.scan.technical_details_open = open;
                    cx.notify();
                });
            },
        )
        .caret_side(CaretSide::Trailing);

        for group in diagnostic_groups(record, strings) {
            disclosure = disclosure.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(s(tokens::SPACE_SM))
                    .child(
                        div()
                            .id(group.heading)
                            .role(Role::Heading)
                            .aria_label(t(group.heading))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(s(tokens::TEXT_SIZE_CAPTION))
                            .text_color(theme.strong)
                            .child(t(group.heading)),
                    )
                    .children(group.rows.into_iter().map(|(key, value)| {
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .min_w_0()
                            .gap(s(tokens::SPACE_3XL))
                            .text_size(s(tokens::TEXT_SIZE_KICKER))
                            .line_height(relative(tokens::LINE_HEIGHT_BODY))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(theme.muted)
                                    .whitespace_normal()
                                    .child(t(key)),
                            )
                            .child(
                                div()
                                    .max_w(relative(0.68))
                                    .min_w_0()
                                    .text_color(theme.text)
                                    .text_right()
                                    .whitespace_normal()
                                    .child(value),
                            )
                    })),
            );
        }

        disclosure.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(page: u32, layout: Layout) -> PageRecord {
        PageRecord {
            page,
            layout,
            confidence: 0.92,
            recommended: Some(OutputMode::Bw),
            reason: Some("bimodal-text".into()),
            rotation: 0,
            content: Default::default(),
            cut: None,
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
        }
    }

    #[test]
    fn reading_order_stays_visible_until_auto_pages_are_resolved() {
        let mut options = Options::default();
        let singles = [record(1, Layout::Single), record(2, Layout::Single)];
        assert!(show_reading_order(&options, &[], 2));
        assert!(show_reading_order(&options, &singles[..1], 2));
        assert!(!show_reading_order(&options, &singles, 2));
        assert!(show_reading_order(
            &options,
            &[record(1, Layout::Spread)],
            1
        ));

        options.page_override_defaults.layout_override = PageLayout::Single;
        assert!(!show_reading_order(&options, &singles[..1], 2));
        options.page_overrides.insert(2, PageOverride::default());
        assert!(show_reading_order(&options, &singles[..1], 2));
        assert!(!show_reading_order(&options, &singles, 2));
    }

    #[test]
    fn reading_order_shows_when_settings_cut_a_page() {
        let mut options = Options {
            layout_mode: LayoutMode::ForceTwoPage,
            ..Options::default()
        };
        assert!(show_reading_order(&options, &[], 1));

        options.layout_mode = LayoutMode::ForceSingle;
        assert!(!show_reading_order(&options, &[], 1));
        options.page_override_defaults.layout_override = PageLayout::Spread;
        assert!(show_reading_order(&options, &[], 1));

        options.page_override_defaults.layout_override = PageLayout::Auto;
        options.page_overrides.insert(
            1,
            PageOverride {
                layout_override: PageLayout::Spread,
                ..PageOverride::default()
            },
        );
        assert!(show_reading_order(&options, &[], 1));
        options.page_overrides.insert(
            1,
            PageOverride {
                manual_split: Some(Split {
                    x_normalized: 0.5,
                    rotation_degrees: 0,
                }),
                ..PageOverride::default()
            },
        );
        assert!(show_reading_order(&options, &[], 1));
    }

    #[test]
    fn technical_details_show_supported_groups_and_rows_in_stable_order() {
        let strings = Strings::default();
        let mut page = record(1, Layout::Single);
        let groups: Vec<_> = diagnostic_groups(&page, &strings).collect();
        assert_eq!(
            groups
                .iter()
                .map(|group| strings.text(group.heading))
                .collect::<Vec<_>>(),
            ["Mode decision", "Geometry"]
        );
        assert_eq!(
            groups[0]
                .rows
                .iter()
                .map(|(key, _)| strings.text(key))
                .collect::<Vec<_>>(),
            ["Recommended output mode", "Reason"]
        );
        assert!(groups[1].rows[0].1.contains("92%"));
        page.reason = None;
        page.recommended = None;
        assert_eq!(diagnostic_groups(&page, &strings).count(), 1);
    }
}
