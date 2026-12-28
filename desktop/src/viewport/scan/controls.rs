//! Scan cleanup settings panel: Document and Page tabs, owned GPUI controls,
//! findings cards, and mixed-scope edits.

use super::super::{Viewer, unit::Unit};
use super::{EditScope, PreviewViewMode, SettingsTab, Side, overlays::FIXED_ALIGNMENTS, text};
use crate::shell::status::{Message as _, Voice};
use crate::{
    ocr::session::fill,
    scan::{
        findings::{self, FindingAnswer},
        job::{
            Layout, MatchedSizeEntry, MatchedSizeReview, PageRecord, SizeReviewAxes, SizeReviewRole,
        },
        preferences::DOCUMENT_MAX_PAGES,
        settings::{
            AUTO_DEWARP_DEPTH_MAX, AUTO_DEWARP_DEPTH_MIN, Alignment, Binarization, CopyScope,
            Despeckle, Half, LayoutMode, MANUAL_SKEW_MAX_DEGREES, MANUAL_SKEW_MIN_DEGREES,
            MARGIN_MAX_MM, Margins, Options, OutputMode, PageLayout, PageOverride, ReadingOrder,
        },
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    ui::{
        CaretSide, Checkbox, CheckboxState, ControlStates as _, Disclosure, Heading as _, Held,
        IconButton, Menu, MenuAnchor, MenuChosen, MenuEntry, MenuItem, NumberChanged,
        NumberCommitted, NumberField, NumberFieldConfig, Popover, PopoverAlign, PopoverSide,
        SegmentOption, SegmentedControl, Select, SelectChanged, SelectOption, Slider,
        SliderChanged, SliderRange, SliderReleased, TooltipExt as _, menu_layer, number_field,
        panel::{self, setting_row},
        popover, select, slider, tokens,
    },
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, ElementId, Entity, FontWeight, Hsla, Modifiers,
    MouseButton, Pixels, Role, ScrollHandle, SharedString, Subscription, Window, canvas, div, font,
    prelude::*, px, relative, rgba, svg,
};
use serde_json::json;
use std::{cell::Cell, rc::Rc, sync::Arc};

#[allow(dead_code)]
pub(super) const RAIL: f32 = 320.;
pub(super) const NARROW_SETTINGS_HEIGHT: f32 = 192.;
/// Manual deskew step size in degrees (PR-S09).
pub(super) const SKEW_STEP_DEGREES: f64 = 0.5;
/// Step for auto-dewarp depth (PR-S09).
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

/// Document-tab Output select choice combining the 4 raster modes with `"Original images"`
/// (`preserve_original_quality = true`), matching Stable's `documentOutputItems`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DocOutputChoice {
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
    pub(super) page_number: Entity<NumberField>,
    scroll: ScrollHandle,
    // Document controls
    pub(super) doc_output: Entity<Select<DocOutputChoice>>,
    doc_layout: Entity<Select<LayoutMode>>,
    doc_binarization: Entity<Select<Binarization>>,
    doc_despeckle: Entity<Select<Despeckle>>,
    pub(super) doc_margin_linked: Entity<NumberField>,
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
    output_info_focus: gpui::FocusHandle,
    doc_placement_popover: Entity<Popover>,
    reset_doc_popover: Entity<Popover>,

    // Page controls
    pub(super) page_layout: Entity<Select<PageLayout>>,
    pub(super) page_output: Entity<Select<Option<OutputMode>>>,
    page_skew: Entity<NumberField>,
    page_margin_linked: Entity<NumberField>,
    page_margin_top: Entity<NumberField>,
    page_margin_bottom: Entity<NumberField>,
    page_margin_left: Entity<NumberField>,
    page_margin_right: Entity<NumberField>,
    page_placement_popover: Entity<Popover>,
    pub(super) apply_scope_menu: Entity<Menu<CopyScope>>,
    apply_scope_bounds: Rc<Cell<Bounds<Pixels>>>,

    // Sync snapshots to avoid redundant edits or clobbering active typing
    synced_language: usize,
    synced_doc_output: Option<DocOutputChoice>,
    synced_doc_output_mode: OutputMode,
    synced_doc_layout: LayoutMode,
    synced_doc_binarization: Binarization,
    synced_doc_despeckle: Despeckle,
    synced_doc_margin_linked: Option<f64>,
    synced_doc_margin_sides: [f64; 4],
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
    output_info_focus: gpui::FocusHandle,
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
    apply_scope_menu: Entity<Menu<CopyScope>>,
    apply_scope_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl ScanControlsUi {
    pub(super) fn margin_feedback(
        &self,
        window: &Window,
        cx: &App,
        options: &Options,
        page: u32,
        context: (bool, SettingsTab, bool),
    ) -> (bool, Option<Margins>) {
        use gpui::Focusable as _;
        let (scope_contains, tab, linked) = context;
        let (mut m, linked_field, linked_old, fields, olds) = match tab {
            SettingsTab::Document => (
                options.margins_mm,
                &self.doc_margin_linked,
                self.synced_doc_margin_linked,
                [
                    (&self.doc_margin_top, Side::Top),
                    (&self.doc_margin_bottom, Side::Bottom),
                    (&self.doc_margin_left, Side::Left),
                    (&self.doc_margin_right, Side::Right),
                ],
                self.synced_doc_margin_sides.map(Some),
            ),
            SettingsTab::Page => (
                options.page(page).margins_mm.unwrap_or(options.margins_mm),
                &self.page_margin_linked,
                self.synced_page_margin_linked,
                [
                    (&self.page_margin_top, Side::Top),
                    (&self.page_margin_bottom, Side::Bottom),
                    (&self.page_margin_left, Side::Left),
                    (&self.page_margin_right, Side::Right),
                ],
                self.synced_page_margin_sides,
            ),
        };
        let focused = |f: &Entity<NumberField>| f.read(cx).focus_handle(cx).is_focused(window);
        let live = |f: &Entity<NumberField>, old: Option<f64>| {
            focused(f)
                .then(|| f.read(cx).value())
                .flatten()
                .filter(|v| Some(*v) != old)
        };
        let active = if linked {
            focused(linked_field)
        } else {
            fields.iter().any(|(f, _)| focused(f))
        };
        let proposed = (|| {
            if tab == SettingsTab::Page && !scope_contains {
                return None;
            }
            if linked {
                m = Margins::all(live(linked_field, linked_old)?);
            } else {
                let (side, value) = fields
                    .into_iter()
                    .zip(olds)
                    .find_map(|((f, side), old)| live(f, old).map(|v| (side, v)))?;
                set_margin_side(&mut m, side, value);
            }
            let m = m.clamped();
            if tab == SettingsTab::Document {
                let mut proposed = options.clone();
                proposed.set_document_margins(m);
                Some(
                    proposed
                        .page(page)
                        .margins_mm
                        .unwrap_or(proposed.margins_mm),
                )
            } else {
                Some(m)
            }
        })();
        (active, proposed)
    }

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
            output_info_focus: self.output_info_focus.clone(),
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
            apply_scope_menu: self.apply_scope_menu.clone(),
            apply_scope_bounds: self.apply_scope_bounds.clone(),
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

fn apply_scope_menu_entries(is_multi: bool, strings: &Strings) -> Vec<MenuEntry<CopyScope>> {
    CopyScope::ALL
        .iter()
        .copied()
        .filter(|&scope| scope != CopyScope::Selected || is_multi)
        .map(|scope| MenuItem::new(scope, strings.text(copy_scope_key(scope)).to_owned()).into())
        .collect()
}

/// Whether `own` produces a split page under `options` and `record`.
fn page_is_effectively_split(
    options: &Options,
    own: &PageOverride,
    record: Option<&PageRecord>,
    shown_split: bool,
) -> bool {
    match own.layout_override {
        PageLayout::Spread | PageLayout::KeepLeft | PageLayout::KeepRight => true,
        PageLayout::Single => false,
        PageLayout::Auto => match options.layout_mode {
            LayoutMode::ForceTwoPage => true,
            LayoutMode::ForceSingle => false,
            LayoutMode::Auto => record.map_or(shown_split, |r| {
                r.layout == Layout::Spread || r.cut.is_some()
            }),
        },
    }
}

/// Concise human-readable names of per-page fields that differ from document defaults.
fn page_changed_fields(
    options: &Options,
    scope_overrides: &[PageOverride],
    strings: &Strings,
) -> Vec<String> {
    let defaults = &options.page_override_defaults;
    let t = |key: &'static str| strings.text(key).to_owned();
    let any = |pred: fn(&PageOverride, &PageOverride) -> bool| {
        scope_overrides.iter().any(|p| pred(p, defaults))
    };
    let mut names = Vec::new();
    if any(|p, d| p.manual_split != d.manual_split) {
        names.push(t("scanCleanup.settings.changedFields.divider"));
    }
    if any(|p, d| p.output_mode_override != d.output_mode_override) {
        names.push(t("scanCleanup.settings.changedFields.output"));
    }
    if any(|p, d| p.layout_override != d.layout_override) {
        names.push(t("scanCleanup.settings.changedFields.layout"));
    }
    if any(|p, d| p.rotation_degrees != d.rotation_degrees) {
        names.push(t("scanCleanup.settings.changedFields.rotation"));
    }
    if any(|p, d| p.margins_mm != d.margins_mm) {
        names.push(t("scanCleanup.settings.changedFields.margins"));
    }
    if any(|p, d| p.manual_content_boxes != d.manual_content_boxes) {
        names.push(t("scanCleanup.settings.changedFields.crop"));
    }
    if any(|p, d| p.manual_zones != d.manual_zones) {
        names.push(t("scanCleanup.settings.changedFields.zones"));
    }
    if any(|p, d| p.manual_skew_degrees != d.manual_skew_degrees) {
        names.push(t("scanCleanup.settings.changedFields.deskew"));
    }
    if any(|p, d| p.placement_overrides != d.placement_overrides) {
        names.push(t("scanCleanup.settings.changedFields.placement"));
    }
    if any(|p, d| p.excluded != d.excluded) {
        names.push(t("scanCleanup.settings.changedFields.excluded"));
    }
    names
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

pub(super) fn binarization_description_key(method: Binarization) -> &'static str {
    match method {
        Binarization::Auto => "scanCleanup.advanced.binarization.description.auto",
        Binarization::Otsu => "scanCleanup.advanced.binarization.description.otsu",
        Binarization::Sauvola => "scanCleanup.advanced.binarization.description.sauvola",
        Binarization::Wolf => "scanCleanup.advanced.binarization.description.wolf",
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
        PageLayout::Auto => "scanCleanup.pages.sameAsAllPages",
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

/// Where the Document tab keeps a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Shown,
    Advanced,
    /// In Advanced, and only while pages are rebuilt as images.
    AdvancedImages,
}

fn order_label(order: ReadingOrder) -> &'static str {
    match order {
        ReadingOrder::Auto => "scanCleanup.settings.automatic",
        ReadingOrder::Ltr => "scanCleanup.layout.leftToRight",
        ReadingOrder::Rtl => "scanCleanup.layout.rightToLeft",
    }
}

/// Every document setting that differs from its default, as the reader sees it
/// (`resolveScanCleanupNonDefaultSettings`), and its place.
fn changed_settings(options: &Options, strings: &Strings) -> Vec<(Place, String)> {
    let defaults = Options::default();
    // Each is called what its control is called.
    let item = |control, value: &str| {
        fill(
            strings.text("scanCleanup.settings.changedValue"),
            &[
                ("name", strings.text(control).to_owned()),
                ("value", value.to_owned()),
            ],
        )
    };
    let switch = |control, on: bool| {
        fill(
            strings.text(if on {
                "scanCleanup.settings.changedOn"
            } else {
                "scanCleanup.settings.changedOff"
            }),
            &[("name", strings.text(control).to_owned())],
        )
    };
    let margins = options.margins_mm;
    let rotation = options.page_override_defaults.rotation_degrees;
    let mut for_all_pages = options.page_override_defaults.clone();
    for_all_pages.rotation_degrees = defaults.page_override_defaults.rotation_degrees;
    let pages = options.page_overrides.len()
        + usize::from(for_all_pages != defaults.page_override_defaults);
    [
        (
            Place::Advanced,
            rotation != defaults.page_override_defaults.rotation_degrees,
            item(
                "scanCleanup.settings.rotation",
                &fill(
                    strings.text("scanCleanup.settings.rotationDegrees"),
                    &[("value", rotation.to_string())],
                ),
            ),
        ),
        (
            Place::Shown,
            options.layout_mode != defaults.layout_mode,
            item(
                "scanCleanup.layout.label",
                strings.text(layout_key(options.layout_mode)),
            ),
        ),
        (
            Place::AdvancedImages,
            options.binarization != defaults.binarization,
            item(
                "scanCleanup.advanced.binarization.label",
                strings.text(binarization_key(options.binarization)),
            ),
        ),
        (
            Place::AdvancedImages,
            options.normalize_illumination != defaults.normalize_illumination,
            switch(
                "scanCleanup.advanced.normalizeIllumination",
                options.normalize_illumination,
            ),
        ),
        (
            Place::Shown,
            options.reading_order != defaults.reading_order,
            item(
                "scanCleanup.layout.readingOrder",
                strings.text(order_label(options.reading_order)),
            ),
        ),
        (
            Place::AdvancedImages,
            options.thickness != defaults.thickness,
            item(
                "scanCleanup.advanced.bwThreshold.label",
                &format_thickness(options.thickness),
            ),
        ),
        (
            Place::Advanced,
            options.crop != defaults.crop,
            switch("scanCleanup.crop.label", options.crop),
        ),
        (
            Place::Advanced,
            options.match_page_size != defaults.match_page_size,
            switch("scanCleanup.pageSize.match", options.match_page_size),
        ),
        (
            Place::Advanced,
            options.page_alignment != defaults.page_alignment,
            item(
                "scanCleanup.settings.contentPlacement",
                strings.text(alignment_key(options.page_alignment)),
            ),
        ),
        (
            Place::Shown,
            margins != defaults.margins_mm,
            strings
                .text("scanCleanup.settingsBadges.items.marginsMm")
                .replace("{left}", &strings.format_decimal(margins.left_mm, 1))
                .replace("{top}", &strings.format_decimal(margins.top_mm, 1))
                .replace("{right}", &strings.format_decimal(margins.right_mm, 1))
                .replace("{bottom}", &strings.format_decimal(margins.bottom_mm, 1)),
        ),
        (
            Place::AdvancedImages,
            options.despeckle_level != defaults.despeckle_level,
            item(
                "scanCleanup.advanced.despeckle.label",
                strings.text(despeckle_key(options.despeckle_level)),
            ),
        ),
        (
            Place::AdvancedImages,
            options.auto_dewarp != defaults.auto_dewarp
                || options.auto_dewarp_depth != defaults.auto_dewarp_depth,
            switch("scanCleanup.advanced.autoDewarp", options.auto_dewarp),
        ),
        (
            Place::AdvancedImages,
            options.skip_blank_pages != defaults.skip_blank_pages,
            switch("scanCleanup.crop.skipBlank", options.skip_blank_pages),
        ),
        (
            Place::Shown,
            options.preserve_original_quality != defaults.preserve_original_quality
                || options.output_mode != defaults.output_mode,
            item(
                "scanCleanup.output.label",
                strings.text(
                    DocOutputChoice::from_options(options)
                        .map_or(output_key(options.output_mode), DocOutputChoice::label_key),
                ),
            ),
        ),
        (
            Place::Shown,
            pages > 0,
            strings
                .text("scanCleanup.settingsBadges.items.pageOverrides")
                .replace("{count}", &strings.format_uint(pages as u64)),
        ),
    ]
    .into_iter()
    .filter_map(|(place, differs, text)| differs.then_some((place, text)))
    .collect()
}

/// "Changed: ..." for the closed Advanced line, so nothing changed is hidden
/// without a word.
fn changed_note(changed: &[String], strings: &Strings) -> Option<String> {
    (!changed.is_empty()).then(|| {
        fill(
            strings.text("scanCleanup.settings.changed"),
            &[("settings", changed.join(", "))],
        )
    })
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
    Unit::Mm.points_to_unit(points).round() as i64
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
    let same = strings.text("scanCleanup.pages.sameAsAllPages").to_owned();
    let first = match inherited_mode {
        Some(mode) if mode != OutputMode::Auto => {
            let desc = fill(
                strings.text("scanCleanup.pages.outputForThisPage"),
                &[("mode", strings.text(output_key(mode)).to_owned())],
            );
            SelectOption::new(None, same).description(desc)
        }
        _ => SelectOption::new(None, same),
    };
    let mut items = vec![first];
    for &mode in &OutputMode::ALL[1..] {
        items.push(SelectOption::new(
            Some(mode),
            strings.text(output_key(mode)).to_owned(),
        ));
    }
    items
}

/// Two sides on a row, or one where two would hide their numbers behind the unit.
fn margin_side_grid([top, bottom, left, right]: [gpui::Div; 4], scale: f32) -> gpui::Div {
    let gap = px(tokens::SPACE_SM * scale);
    let row = |first: gpui::Div, second: gpui::Div| {
        let side = |cell: gpui::Div| {
            cell.flex_basis(px(panel::NUMBER_WIDTH * scale))
                .max_w_full()
        };
        div()
            .flex()
            .flex_wrap()
            .w_full()
            .gap(gap)
            .child(side(first))
            .child(side(second))
    };
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(gap)
        .child(row(top, bottom))
        .child(row(left, right))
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

fn margins_heading(label: AnyElement, link: impl IntoElement, scale: f32) -> AnyElement {
    div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(tokens::SPACE_SM * scale))
        .child(div().flex_1().min_w_0().child(label))
        .child(link)
        .into_any_element()
}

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
    let left = div()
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
                    div()
                        .debug_selector(move || format!("{id_prefix}-reset"))
                        .child(
                            IconButton::new(
                                SharedString::from(format!("{id_prefix}-reset")),
                                "ph:arrow-counter-clockwise",
                                reset_label,
                            )
                            .size(s(20.0))
                            .icon_size(s(12.0))
                            .on_click(move |event, window, cx| handler(event, window, cx)),
                        ),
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
    wait: Option<SharedString>,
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
                .bg(theme.raised.on)
                .text_color(theme.primary)
                .child(
                    div()
                        .font(font(tokens::FONT_MONO[0]))
                        .text_size(s(tokens::TEXT_SIZE_CAPTION))
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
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
                    .disabled(wait.is_some())
                    .disabled_reason(wait.unwrap_or_default())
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
    scale: f32,
    cx: &App,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    let is_open = pop.read(cx).is_open();

    let trigger_text = if mixed {
        strings.text("scanCleanup.settings.mixed").to_owned()
    } else if let Some(alignment) = selected {
        strings.text(alignment_key(alignment)).to_owned()
    } else {
        strings.text("scanCleanup.pages.sameAsAllPages").to_owned()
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
                .control_states(theme.raised, if is_open { Held::Open } else { Held::Off })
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
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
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
        .text_color(if ink_selected {
            theme.primary
        } else {
            theme.text
        })
        .keyboard_control(*theme)
        .control_states(theme.raised, ink_selected)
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
            let btn = IconButton::new(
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
            })
            .states(theme.raised);
            row_el = row_el.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-anchor-{row_idx}-{col_idx}"))
                    .child(btn),
            );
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
        .max_w_full()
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
        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .when(disabled, |d| {
            d.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!disabled, |d| {
            d.keyboard_control(*theme)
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
    panel::control(el).into_any_element()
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
                            strings.format_percent((record.confidence * 100.0).round() as i64),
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
            let apply_scope_menu = Menu::new(cx);
            let apply_scope_bounds = Rc::new(Cell::new(Bounds::default()));

            let mut subs = Vec::new();
            subs.push(cx.subscribe(
                &apply_scope_menu,
                |viewer, _, MenuChosen(scope): &MenuChosen<CopyScope>, cx| {
                    viewer.scan_copy_page_to_scope(*scope, cx);
                },
            ));
            subs.push(cx.subscribe(
                &doc_output,
                |viewer, _, SelectChanged(choice): &SelectChanged<DocOutputChoice>, cx| {
                    let choice = *choice;
                    let mode = choice.output_mode();
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_output = Some(choice);
                        if let Some(mode) = mode {
                            ui.synced_doc_output_mode = mode;
                        }
                    }
                    viewer.scan_edit(
                        |o| match mode {
                            Some(mode) => o.set_document_output(mode),
                            None => o.preserve_original_quality = true,
                        },
                        cx,
                    );
                },
            ));
            subs.push(cx.subscribe(
                &doc_layout,
                |viewer, _, SelectChanged(mode): &SelectChanged<LayoutMode>, cx| {
                    let mode = *mode;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_doc_layout = mode;
                    }
                    viewer.scan_edit(|o| o.set_document_layout(mode), cx);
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
                    viewer.scan_apply_doc_margin_linked(*val, cx);
                },
            ));
            for (idx, (field, side)) in [
                (&doc_margin_top, Side::Top),
                (&doc_margin_bottom, Side::Bottom),
                (&doc_margin_left, Side::Left),
                (&doc_margin_right, Side::Right),
            ]
            .into_iter()
            .enumerate()
            {
                subs.push(cx.subscribe(
                    field,
                    move |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                        viewer.scan_apply_doc_margin_side(idx, side, *val, cx);
                    },
                ));
            }
            subs.push(cx.subscribe(
                &doc_dewarp_depth,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    viewer.scan_apply_doc_dewarp_depth(*val, cx);
                },
            ));

            subs.push(cx.subscribe(
                &page_layout,
                |viewer, _, SelectChanged(layout): &SelectChanged<PageLayout>, cx| {
                    let layout = *layout;
                    if let Some(ui) = viewer.scan.controls_ui.as_mut() {
                        ui.synced_page_layout = Some(layout);
                    }
                    viewer.scan_edit_scope(|p| p.choose_layout(layout), cx);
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
                    viewer.scan_apply_page_skew(*val, cx);
                },
            ));
            subs.push(cx.subscribe(
                &page_margin_linked,
                |viewer, _, NumberCommitted(val): &NumberCommitted, cx| {
                    viewer.scan_apply_page_margin_linked(*val, cx);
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
                        viewer.scan_apply_page_margin_side(idx, side, *val, cx);
                    },
                ));
            }

            for field in [
                &doc_margin_linked,
                &doc_margin_top,
                &doc_margin_bottom,
                &doc_margin_left,
                &doc_margin_right,
                &page_margin_linked,
                &page_margin_top,
                &page_margin_bottom,
                &page_margin_left,
                &page_margin_right,
            ] {
                subs.push(cx.subscribe(field, |_, _, _: &NumberChanged, cx| cx.notify()));
            }
            let page_number = NumberField::new(
                NumberFieldConfig::range(1., self.scan_page_count().into(), 1.),
                Some(self.scan.page.into()),
                strings.text("scanCleanup.pages.title"),
                cx,
            );
            subs.push(cx.subscribe(
                &page_number,
                |viewer, _, NumberCommitted(value): &NumberCommitted, cx| {
                    if let Some(page) = value {
                        viewer.scan_page_to(*page as u32, cx);
                    }
                },
            ));
            let ui = ScanControlsUi {
                page_number,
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
                output_info_focus: cx.focus_handle().tab_stop(true),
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
                apply_scope_menu,
                apply_scope_bounds,
                synced_language: lang,
                synced_doc_output: doc_output_choice,
                synced_doc_output_mode: options.output_mode,
                synced_doc_layout: options.layout_mode,
                synced_doc_binarization: options.binarization,
                synced_doc_despeckle: options.despeckle_level,
                synced_doc_margin_linked: margins_uniform(options.margins_mm),
                synced_doc_margin_sides: [
                    options.margins_mm.top_mm,
                    options.margins_mm.bottom_mm,
                    options.margins_mm.left_mm,
                    options.margins_mm.right_mm,
                ],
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

        let total = self.scan_page_count();
        let Some(ui) = self.scan.controls_ui.as_mut() else {
            unreachable!("controls_ui initialized above");
        };

        if ui.page_number.read(cx).config().max != Some(total.into()) {
            ui.page_number.update(cx, |field, cx| {
                field.set_config(NumberFieldConfig::range(1., total.into(), 1.), None, cx)
            });
        }
        if ui.synced_page_key.0 != self.scan.page {
            ui.page_number.update(cx, |field, cx| {
                field.set_value(Some(self.scan.page.into()), None, cx)
            });
        }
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
        let doc_margin_linked_val = margins_uniform(options.margins_mm);
        if ui.synced_doc_margin_linked != doc_margin_linked_val {
            ui.synced_doc_margin_linked = doc_margin_linked_val;
            ui.doc_margin_linked
                .update(cx, |f, cx| f.set_value(doc_margin_linked_val, None, cx));
        }
        let doc_margin_side_vals = [
            options.margins_mm.top_mm,
            options.margins_mm.bottom_mm,
            options.margins_mm.left_mm,
            options.margins_mm.right_mm,
        ];
        if ui.synced_doc_margin_sides != doc_margin_side_vals {
            let fields = [
                &ui.doc_margin_top,
                &ui.doc_margin_bottom,
                &ui.doc_margin_left,
                &ui.doc_margin_right,
            ];
            for (idx, field) in fields.into_iter().enumerate() {
                if ui.synced_doc_margin_sides[idx] != doc_margin_side_vals[idx] {
                    ui.synced_doc_margin_sides[idx] = doc_margin_side_vals[idx];
                    let val = doc_margin_side_vals[idx];
                    field.update(cx, |f, cx| f.set_value(Some(val), None, cx));
                }
            }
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
            let fields = [
                &ui.page_margin_top,
                &ui.page_margin_bottom,
                &ui.page_margin_left,
                &ui.page_margin_right,
            ];
            for (idx, field) in fields.into_iter().enumerate() {
                if page_changed || ui.synced_page_margin_sides[idx] != page_margin_side_vals[idx] {
                    ui.synced_page_margin_sides[idx] = page_margin_side_vals[idx];
                    let val = page_margin_side_vals[idx];
                    field.update(cx, |f, cx| f.set_value(val, None, cx));
                }
            }
        }

        ui.handles()
    }

    fn scan_apply_doc_margin_linked(&mut self, val: Option<f64>, cx: &mut Context<Self>) {
        let Some(mm) = val else {
            return;
        };
        let next = Margins::all(mm).clamped();
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_doc_margin_linked = Some(next.top_mm);
        }
        self.scan_edit(|o| o.set_document_margins(next), cx);
    }

    fn scan_apply_doc_margin_side(
        &mut self,
        idx: usize,
        side: Side,
        val: Option<f64>,
        cx: &mut Context<Self>,
    ) {
        let Some(mm) = val else {
            return;
        };
        let mut next = self.scan_options(cx).margins_mm;
        set_margin_side(&mut next, side, mm);
        let next = next.clamped();
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_doc_margin_sides[idx] = margin_side(next, side);
        }
        self.scan_edit(|o| o.set_document_margins(next), cx);
    }

    fn scan_apply_doc_dewarp_depth(&mut self, val: Option<f64>, cx: &mut Context<Self>) {
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_doc_dewarp_depth = val;
        }
        if self.scan_options(cx).auto_dewarp_depth != val {
            self.scan_edit(|o| o.auto_dewarp_depth = val, cx);
        }
    }

    fn scan_apply_page_skew(&mut self, val: Option<f64>, cx: &mut Context<Self>) {
        // Match Stable's `emitManualSkew`: blurring an automatic page without
        // changing its displayed baseline (0°) must not write a manual override.
        let unchanged = self
            .scan
            .controls_ui
            .as_ref()
            .is_some_and(|ui| ui.synced_page_skew == val);
        if unchanged {
            return;
        }
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_page_skew = val;
        }
        self.scan_edit_scope(|p| p.manual_skew_degrees = val, cx);
    }

    fn scan_apply_page_margin_linked(&mut self, val: Option<f64>, cx: &mut Context<Self>) {
        let Some(mm) = val else {
            return;
        };
        let next = Margins::all(mm).clamped();
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_page_margin_linked = Some(next.top_mm);
        }
        self.scan_edit_scope(|p| p.margins_mm = Some(next), cx);
    }

    fn scan_apply_page_margin_side(
        &mut self,
        idx: usize,
        side: Side,
        val: Option<f64>,
        cx: &mut Context<Self>,
    ) {
        let Some(mm) = val else {
            return;
        };
        let clamped = mm.clamp(0.0, MARGIN_MAX_MM);
        if let Some(ui) = self.scan.controls_ui.as_mut() {
            ui.synced_page_margin_sides[idx] = Some(clamped);
        }
        let doc_margins = self.scan_options(cx).margins_mm;
        self.scan_edit_scope(
            |p| {
                let mut m = p.margins_mm.unwrap_or(doc_margins);
                set_margin_side(&mut m, side, clamped);
                p.margins_mm = Some(m.clamped());
            },
            cx,
        );
    }

    /// Synchronously commits any in-progress scan panel number field against its current
    /// page/scope before Run, page/selection changes, tab switches, or link toggles.
    pub(in crate::viewport) fn scan_commit_active_numbers(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = self.scan.controls_ui.as_ref() else {
            return;
        };
        match self.scan.settings_tab {
            SettingsTab::Document => {
                let linked = ui.doc_margin_linked.clone();
                let sides = [
                    (0, Side::Top, ui.doc_margin_top.clone()),
                    (1, Side::Bottom, ui.doc_margin_bottom.clone()),
                    (2, Side::Left, ui.doc_margin_left.clone()),
                    (3, Side::Right, ui.doc_margin_right.clone()),
                ];
                let dewarp = ui.doc_dewarp_depth.clone();
                if let Some(val) = linked.update(cx, |f, cx| f.commit_value(cx)) {
                    self.scan_apply_doc_margin_linked(val, cx);
                }
                for (idx, side, field) in sides {
                    if let Some(val) = field.update(cx, |f, cx| f.commit_value(cx)) {
                        self.scan_apply_doc_margin_side(idx, side, val, cx);
                    }
                }
                if let Some(val) = dewarp.update(cx, |f, cx| f.commit_value(cx)) {
                    self.scan_apply_doc_dewarp_depth(val, cx);
                }
            }
            SettingsTab::Page => {
                let skew = ui.page_skew.clone();
                let linked = ui.page_margin_linked.clone();
                let sides = [
                    (0, Side::Top, ui.page_margin_top.clone()),
                    (1, Side::Bottom, ui.page_margin_bottom.clone()),
                    (2, Side::Left, ui.page_margin_left.clone()),
                    (3, Side::Right, ui.page_margin_right.clone()),
                ];
                if let Some(val) = skew.update(cx, |f, cx| f.commit_value(cx)) {
                    self.scan_apply_page_skew(val, cx);
                }
                if let Some(val) = linked.update(cx, |f, cx| f.commit_value(cx)) {
                    self.scan_apply_page_margin_linked(val, cx);
                }
                for (idx, side, field) in sides {
                    if let Some(val) = field.update(cx, |f, cx| f.commit_value(cx)) {
                        self.scan_apply_page_margin_side(idx, side, val, cx);
                    }
                }
            }
        }
    }

    pub(super) fn scan_menu_layer(&self, cx: &App) -> Option<AnyElement> {
        let ui = self.scan.controls_ui.as_ref()?;
        menu_layer(&ui.apply_scope_menu, cx)
    }

    /// Idempotent request to start/retry detection without stopping an active check
    /// (for example, one started from a linked pane before this toolbar redrew).
    pub(super) fn scan_retry_detection(&mut self, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        if let Some(shared) = self.shared().cloned() {
            let pages = self.scan_page_count();
            shared.update(cx, |document, cx| {
                if document
                    .scan
                    .detecting
                    .as_ref()
                    .is_some_and(|d| !d.stop.stopped())
                {
                    return;
                }
                document.scan.retry();
                document.open_scan(pages, cx);
            });
            cx.notify();
        }
    }

    pub(super) fn scan_toggle_detection(&mut self, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        if let Some(shared) = self.shared().cloned() {
            let pages = self.scan_page_count();
            shared.update(cx, |document, cx| {
                if document
                    .scan
                    .detecting
                    .as_ref()
                    .is_some_and(|d| !d.stop.stopped())
                {
                    document.stop_scan_detection(cx);
                } else {
                    document.scan.retry();
                    document.ensure_scan_detection(pages, cx);
                }
            });
            cx.notify();
        }
    }

    pub(super) fn scan_start_run(&mut self, pages: Option<Vec<u32>>, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        self.scan_commit_active_numbers(cx);
        if self.scan_run_in_progress(cx) {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let Some(view) = &self.document else {
            return;
        };
        let page_boxes = view.pages.as_slice().into();
        let revision = view.revision.clone();
        let shown = self.shown_generation();
        let source = cx.weak_entity();
        let started = shared.update(cx, |document, cx| {
            document
                .current(shown)
                .map_err(|_| "scanCleanup.documentChangedBeforeRun")?;
            document.start_scan_run(pages.clone(), page_boxes, source, Some(&revision), cx)
        });
        if matches!(started, Err("scanCleanup.errors.alreadyRunning")) {
            return;
        }
        self.record(json!({"event": "scan-run", "pages": pages,
            "refused": started.err()}));
        self.scan_set_refused(started.err());
        cx.notify();
    }

    pub(super) fn scan_stop_run(&mut self, serial: u64, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |document, cx| {
                let scan = &document.scan;
                let current = scan
                    .run
                    .as_ref()
                    .map(|run| run.serial)
                    .or_else(|| scan.queued_run.as_ref().map(|run| run.serial));
                if current == Some(serial) {
                    document.stop_scan_run(cx);
                }
            });
            cx.notify();
        }
    }

    fn scan_reset_page_overrides(&mut self, cx: &mut Context<Self>) {
        let pages = self.scan_scope_pages();
        self.scan_edit(|o| o.reset_pages(pages.iter().copied()), cx);
    }

    fn scan_set_margins_linked(&mut self, linked: bool, cx: &mut Context<Self>) {
        self.scan_commit_active_numbers(cx);
        self.scan.margins_linked = linked;
        self.scan.margin_boundary_visible = false;
        if linked {
            let options = self.scan_options(cx);
            match self.scan.settings_tab {
                SettingsTab::Document => {
                    if options.page_override_defaults.margins_mm.is_some()
                        || margins_uniform(options.margins_mm).is_none()
                    {
                        let target = Margins::all(options.margins_mm.top_mm).clamped();
                        self.scan_edit(|o| o.set_document_margins(target), cx);
                    }
                }
                SettingsTab::Page => {
                    let scope_overrides = self.scan_scope_overrides(&options);
                    let effective = resolve_mixed(
                        scope_overrides
                            .iter()
                            .map(|p| p.margins_mm.unwrap_or(options.margins_mm)),
                    );
                    if let ScopeValue::Uniform(margins) = effective
                        && margins_uniform(margins).is_none()
                    {
                        let target = Margins::all(margins.top_mm).clamped();
                        self.scan_edit_scope(|p| p.margins_mm = Some(target), cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn scan_copy_page_to_scope(&mut self, scope: CopyScope, cx: &mut Context<Self>) {
        self.scan_commit_active_numbers(cx);
        let total = self.scan_page_count();
        let selected = self.scan_selected_pages();
        if scope == CopyScope::Selected && selected.len() < 2 {
            return;
        }
        let leader = self.scan.page;
        self.scan_edit(
            |o| o.copy_page_to_scope(leader, total, &selected, scope),
            cx,
        );
        self.record(json!({
            "event": "scan-copy-scope",
            "page": leader,
            "scope": format!("{scope:?}"),
        }));
    }

    pub(super) fn scan_open_apply_scope_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scan_commit_active_numbers(cx);
        let handles = self.ensure_scan_controls_ui(cx);
        let menu = handles.apply_scope_menu;
        if menu.read(cx).is_open() {
            menu.update(cx, |menu, cx| menu.close(window, cx));
            cx.notify();
            return;
        }
        let is_multi = self.scan_selected_pages().len() >= 2;
        let strings = cx.global::<Settings>().active.strings.clone();
        let entries = apply_scope_menu_entries(is_multi, &strings);
        let label = strings
            .text("scanCleanup.settings.applyThisPageTo")
            .to_owned();
        let bounds = handles.apply_scope_bounds.get();
        let anchor = if f32::from(bounds.size.width) > 0.0 && f32::from(bounds.size.height) > 0.0 {
            MenuAnchor::BelowEnd(bounds)
        } else {
            MenuAnchor::Point(window.mouse_position())
        };
        menu.update(cx, |menu, cx| {
            menu.open(label, entries, anchor, 200.0, window, cx);
        });
        cx.notify();
    }

    fn scan_apply_finding_answer(
        &mut self,
        answer: FindingAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = self.scan.page;
        match answer {
            FindingAnswer::CheckCrop(half) => {
                // The box is shown and changed on the source page.
                self.scan_consume_auto_switch();
                self.scan.preview_view_mode = PreviewViewMode::Original;
                self.scan_close_zones();
                self.scan.compare_original_held = false;
                self.scan.crop_focus = Some(half);
                if let Some(focus) = self.scan.focus.clone() {
                    window.focus(&focus, cx);
                }
                self.record(
                    json!({"event": "scan-finding-check-crop", "page": page, "half": half.id()}),
                );
            }
            FindingAnswer::KeepThisSize => {
                self.scan_consume_auto_switch();
                if let Some(shared) = self.shared().cloned() {
                    shared.update(cx, |document, cx| {
                        if document
                            .scan
                            .acknowledge_size_page(document.generation, page)
                        {
                            cx.notify();
                        }
                    });
                    self.record(json!({"event": "scan-finding-keep-size", "page": page}));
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
        cx.notify();
    }

    fn settings_column(&self, scale: f32) -> panel::Column {
        let width = if self.scan_narrow() {
            f32::from(self.pane.width) - super::rail::NARROW_PAGE_LIST
        } else {
            self.scan.settings_width - 1.
        };
        panel::Column::new(width, scale)
    }

    /// Renders the Scan Cleanup Settings Panel (`ScanCleanupSettingsPanel.vue` parity) with
    /// Document and Page tabs backed by persistent GPUI controls from `crate::ui`.
    pub(super) fn scan_rail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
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
        let column = self.settings_column(scale);
        let tab_bar = column
            .toolbar(theme)
            .id("scan-settings-tab-bar")
            .min_h(s(tokens::SCAN_HEADER_HEIGHT))
            .debug_selector(|| "scan-settings-tab-bar".into())
            .flex()
            .flex_none()
            .flex_col()
            .pt(s(tokens::SPACE_10XL))
            .pb(s(tokens::SPACE_SM))
            .child(panel::control(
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
                .on_change(move |next, _, cx| {
                    viewer_tab.update(cx, |viewer, cx| {
                        viewer.scan_consume_auto_switch();
                        if viewer.scan.settings_tab != next {
                            viewer.scan_commit_active_numbers(cx);
                            viewer.scan.settings_tab = next;
                            viewer.scan.margin_boundary_visible = false;
                            cx.notify();
                        }
                    });
                }),
            ));

        let body_content = match self.scan.settings_tab {
            _ if self.shared().is_some_and(|d| d.read(cx).scan_verifying()) => {
                let reason = if self
                    .shared()
                    .is_some_and(|d| d.read(cx).scan_verification_failed())
                {
                    Some("scanCleanup.detectAll.failed")
                } else {
                    self.scan_choices_loading
                        .is_shown()
                        .then_some("scanCleanup.runDisabled.loadingChoices")
                };
                div()
                    .id("scan-review-wait")
                    .text_color(theme.muted)
                    .when_some(reason, |el, key| {
                        let notice = strings.text(key).to_owned();
                        el.debug_selector(|| "scan-review-wait".into())
                            .message(Voice::Status, notice.clone())
                            .child(notice)
                    })
                    .into_any_element()
            }
            SettingsTab::Document => {
                self.scan_document_tab(&options, &handles, &strings, theme, dark, scale, cx)
            }
            SettingsTab::Page => {
                self.scan_page_tab(&options, &handles, &strings, theme, dark, scale, cx)
            }
        };

        if self.pane_visible
            && !self.scan.settings_reset_shown
            && let Some(profile) = crate::workspace::session::profile(cx)
        {
            self.scan.settings_reset_shown = crate::scan::preferences::take_reset(&profile);
        }

        let not_stored = self
            .shared()
            .and_then(|shared| shared.read(cx).scan.not_stored);

        let scroll_body = div()
            .id("scan-settings-scroll")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&handles.scroll)
            .child(
                column
                    .element()
                    .flex_none()
                    .pt(s(tokens::SPACE_5XL))
                    .pb(s(tokens::SPACE_10XL))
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
                if self.scan_narrow() {
                    el.flex_1()
                        .w_full()
                        .min_h(px(NARROW_SETTINGS_HEIGHT))
                        .border_t_1()
                } else {
                    el.flex_none()
                        .w(px(self.scan.settings_width))
                        .h_full()
                        .min_h_0()
                }
            })
            .child(tab_bar)
            .when(self.scan.settings_reset_shown, |el| {
                let notice = strings.text("scanCleanup.settingsReset").to_owned();
                el.child(
                    column
                        .element()
                        .id("scan-settings-reset")
                        .flex_none()
                        .pt(s(tokens::SPACE_3XL))
                        .message(Voice::Status, notice.clone())
                        .text_color(theme.warning)
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .whitespace_normal()
                        .child(notice),
                )
            })
            .when_some(not_stored, |el, reason| {
                let detail = fill(
                    strings.text(reason.detail_key()),
                    &[("max", DOCUMENT_MAX_PAGES.to_string())],
                );
                let title = strings
                    .text("scanCleanup.choicesNotStored.title")
                    .to_owned();
                el.child(
                    column
                        .element()
                        .id("scan-choices-not-saved")
                        .debug_selector(|| "scan-choices-not-saved".into())
                        .flex_none()
                        .pt(s(tokens::SPACE_3XL))
                        .message(Voice::Status, title.clone())
                        .text_color(theme.muted)
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .whitespace_normal()
                        .app_tooltip(detail, "")
                        .child(title),
                )
            })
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
        let palette = crate::ui::contrast::palette(dark);

        let shared = self.shared();
        let pages = shared
            .as_ref()
            .and_then(|shared| {
                let doc = shared.read(cx);
                doc.scan.current(doc.generation)
            })
            .map_or(&[][..], |records| records.pages.as_slice());
        let blank_page_count = pages.iter().filter(|page| page.blank()).count();

        let preview_output_mode =
            self.scan_preview_output_mode(options, &options.page(self.scan.page), cx);

        let column = self.settings_column(scale);
        let stacked_rows = column.stacked();
        let has_doc_overrides = *options != Options::default();

        let matched_size_summary = self.shared().and_then(|shared| {
            let doc = shared.read(cx);
            matched_size_summary_from_review(doc.scan.displayed_size(doc.generation)?, strings)
        });

        // --- 1. Output group ---
        let output_info_body = div()
            .flex()
            .flex_col()
            .w(s(tokens::SCAN_DETAILS_WIDTH) - px(2.0))
            .when(self.pane.width > px(0.0), |body| {
                body.max_w(self.pane.width - s(2.0 * tokens::SPACE_3XL) - px(2.0))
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
        let notice = t("scanCleanup.imageOnly");
        let details = t("scanCleanup.details");
        let tip = t("scanCleanup.rasterNotice");
        let output_details_trigger = div()
            .id("scan-output-details-btn")
            .debug_selector(|| "scan-output-details-btn".into())
            .role(Role::Button)
            .aria_label(SharedString::from(format!("{notice} {details}")))
            .aria_expanded(info_pop.read(cx).is_open())
            .keyboard_control(*theme)
            .track_focus(&handles.output_info_focus)
            .app_tooltip(tip.clone(), "")
            .flex()
            .items_start()
            .gap(s(tokens::SPACE_SM))
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(relative(tokens::LINE_HEIGHT_BODY))
            .text_color(theme.muted)
            .on_click(move |_, window, cx| {
                info_pop.update(cx, |p, cx| p.toggle(window, cx));
            })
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
                    .child(div().max_w_full().whitespace_normal().child(notice))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary)
                            .child(details),
                    ),
            );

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
                    .debug_selector(|| "scan-doc-output-label".into())
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .child(t("scanCleanup.output.label")),
            )
            .child(panel::control(
                select(
                    &handles.doc_output,
                    "scan-doc-output",
                    t("scanCleanup.output.label"),
                    cx,
                )
                .whole_label()
                .fit_content(),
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
                    popover(
                        &handles.output_info_popover,
                        "scan-output-info-popover",
                        t("scanCleanup.details"),
                        output_details_trigger,
                        output_info_body,
                        cx,
                    )
                    .focus_tooltip(&handles.output_info_focus, tip)
                    .side(PopoverSide::Bottom)
                    .align(PopoverAlign::Center),
                )
            });

        // --- 2. Layout group ---
        // Native detection publishes the complete batch, so progress cannot hide this row early.
        let show_reading_order = show_reading_order(options, pages, self.scan_page_count());
        let wait = self.scan_geometry_wait(cx);
        let doc_rotation = options.page_override_defaults.rotation_degrees;
        let viewer_doc_rot = cx.entity();
        let direction = self
            .scan_preview_records(cx)
            .filter(|_| options.reading_order == ReadingOrder::Auto)
            .map(|r| t(order_label(r.book_order.unwrap_or(ReadingOrder::Ltr))));
        let orders = ReadingOrder::ALL
            .iter()
            .map(|&order| SegmentOption::new(order, t(order_label(order))))
            .collect();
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
        .equal_widths(!stacked_rows)
        .disabled(wait.is_some())
        .on_change(move |deg, _, cx| {
            viewer_doc_rot.update(cx, |viewer, cx| {
                viewer.scan_edit(|o| o.edit_all_pages(|p| p.rotate_to(deg)), cx);
            });
        });

        let doc_rotation_row = setting_row(
            stacked_rows,
            div()
                .debug_selector(|| "scan-doc-rotation-label".into())
                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .whitespace_normal()
                .child(t("scanCleanup.settings.rotation"))
                .into_any_element(),
            div()
                .id("scan-doc-rotation-control")
                .debug_selector(|| "scan-doc-rotation-control".into())
                .when_some(wait.clone(), |el, wait| el.app_tooltip(wait, ""))
                .when(stacked_rows, |el| el.w_full())
                .when(!stacked_rows, |el| el.flex_none().min_w(s(164.0)))
                .child(doc_rotation_control)
                .into_any_element(),
            scale,
        );

        let layout_section = panel::section(theme, scale)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_MD))
                    .child(panel::title(theme, scale).child(t("scanCleanup.groups.layout")))
                    .child(panel::control(
                        select(
                            &handles.doc_layout,
                            "scan-doc-layout",
                            t("scanCleanup.layout.label"),
                            cx,
                        )
                        .whole_label()
                        .fit_content(),
                    )),
            )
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
                        .child(panel::control(
                            SegmentedControl::new(
                                "scan-doc-reading-order",
                                t("scanCleanup.layout.readingOrder"),
                                orders,
                                options.reading_order,
                            )
                            .on_change(move |order, _, cx| {
                                viewer_ro.update(cx, |viewer, cx| {
                                    viewer.scan_edit(|o| o.reading_order = order, cx);
                                });
                            }),
                        ))
                        .child(
                            div()
                                .id("scan-doc-auto-direction")
                                .h(s(tokens::CONTROL_HEIGHT_SM))
                                .flex_none()
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .text_color(theme.muted)
                                .children(direction),
                        ),
                )
            });

        let skip_blank = div()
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
                        .child(strings.count("scanCleanup.crop.blankDetected", blank_page_count)),
                )
            });

        // --- 3. Margins, and the crop and size settings of Advanced ---
        let viewer_crop = cx.entity();
        let viewer_match = cx.entity();
        let viewer_link = cx.entity();
        let viewer_place = cx.entity();
        let margins_linked = self.scan.margins_linked;

        let doc_margins_link_btn = div()
            .debug_selector(|| "scan-doc-margins-link".into())
            .child(
                IconButton::new(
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
                        viewer.scan_set_margins_linked(!viewer.scan.margins_linked, cx);
                    });
                }),
            );

        let doc_margins_label = div()
            .debug_selector(|| "scan-doc-margins-label".into())
            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.strong)
            .whitespace_normal()
            .child(t("scanCleanup.margins.title"))
            .into_any_element();
        let doc_margins_block: AnyElement = if margins_linked {
            let input_field = column.number(
                number_field(
                    &handles.doc_margin_linked,
                    "scan-doc-margin-all",
                    t("scanCleanup.margins.all"),
                    dec_label.clone(),
                    inc_label.clone(),
                    cx,
                )
                .unit_suffix(unit_mm),
            );
            let (label, control) = if stacked_rows {
                // The number needs the whole row, so the link stands beside the label.
                (
                    margins_heading(doc_margins_label, doc_margins_link_btn, scale),
                    input_field.into_any_element(),
                )
            } else {
                let control = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(tokens::SPACE_SM))
                    .child(input_field.width(s(panel::NUMBER_WIDTH)))
                    .child(doc_margins_link_btn)
                    .into_any_element();
                (doc_margins_label, control)
            };
            div()
                .id("scan-doc-margins-group")
                .w_full()
                .min_w_0()
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(setting_row(stacked_rows, label, control, scale))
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
                        column.number(
                            number_field(
                                entity,
                                id,
                                t(side.margin_key()),
                                dec_label.clone(),
                                inc_label.clone(),
                                cx,
                            )
                            .unit_suffix(unit_mm.clone()),
                        ),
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
                .child(margins_heading(
                    doc_margins_label,
                    doc_margins_link_btn,
                    scale,
                ))
                .child(margin_side_grid(
                    [
                        make_side_cell(&handles.doc_margin_top, "scan-doc-margin-top", Side::Top),
                        make_side_cell(
                            &handles.doc_margin_bottom,
                            "scan-doc-margin-bottom",
                            Side::Bottom,
                        ),
                        make_side_cell(
                            &handles.doc_margin_left,
                            "scan-doc-margin-left",
                            Side::Left,
                        ),
                        make_side_cell(
                            &handles.doc_margin_right,
                            "scan-doc-margin-right",
                            Side::Right,
                        ),
                    ],
                    scale,
                ))
                .into_any_element()
        };

        let margins_section = div()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .child(doc_margins_block);

        let mut crop_size = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(
                Checkbox::new("scan-doc-crop", CheckboxState::from(options.crop))
                    .label(t("scanCleanup.crop.label"))
                    .on_change(move |checked, _, cx| {
                        viewer_crop.update(cx, |viewer, cx| {
                            viewer.scan_edit(|o| o.crop = checked, cx);
                        });
                    }),
            )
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
                    .id("scan-size-summary")
                    .debug_selector(|| "scan-size-summary".into())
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
                                        .map(crate::ui::navigation_cursor)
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
                crop_size = crop_size.child(summary_el);
            }

            let choose_doc_placement: AlignmentCallback = Arc::new(move |alignment, _, cx| {
                viewer_place.update(cx, |viewer, cx| {
                    viewer.scan_edit(|o| o.page_alignment = alignment, cx);
                });
            });
            let ink_dewarp_hint =
                options.page_alignment == Alignment::Ink && options.auto_dewarp && !lossless;
            crop_size = crop_size.child(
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
            .child(margins_section);

        {
            let mut footer = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(tokens::SPACE_10XL))
                .border_t_1()
                .border_color(theme.border)
                .gap(s(tokens::SPACE_3XL));

            let changed: Vec<String> = changed_settings(options, strings)
                .into_iter()
                .filter(|(place, _)| match place {
                    Place::Shown => false,
                    Place::Advanced => true,
                    Place::AdvancedImages => !lossless,
                })
                .map(|(_, text)| text)
                .collect();
            let mut disclosure = self
                .scan_advanced(&changed, strings, cx)
                .child(doc_rotation_row);
            if !lossless {
                disclosure = disclosure.child(skip_blank);
            }
            disclosure = disclosure.child(crop_size);

            if !lossless {
                let shown_thickness = handles.live_thickness.unwrap_or(options.thickness);
                let viewer_illum = cx.entity();
                let viewer_dewarp = cx.entity();
                let viewer_dewarp_reset = cx.entity();

                // Binarization
                let binarization_note = t(binarization_description_key(options.binarization));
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
                        .child(
                            select(
                                &handles.doc_binarization,
                                "scan-doc-binarization",
                                t("scanCleanup.advanced.binarization.label"),
                                cx,
                            )
                            .reserve_label_height()
                            .aria_description(binarization_note.clone()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "scan-doc-binarization-note".into())
                                .text_size(s(tokens::TEXT_SIZE_KICKER))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(binarization_note),
                        ),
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
                                .child(div().w(px(1.0)).h(s(tokens::SPACE_LG)).bg(theme.border))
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
                        .child(panel::control(
                            select(
                                &handles.doc_despeckle,
                                "scan-doc-despeckle",
                                t("scanCleanup.advanced.despeckle.label"),
                                cx,
                            )
                            .whole_label()
                            .fit_content(),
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
                        None,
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
            }
            footer = footer.child(disclosure);

            if has_doc_overrides {
                let pop_reset = handles.reset_doc_popover.clone();
                let pop_cancel = handles.reset_doc_popover.clone();
                let pop_confirm = handles.reset_doc_popover.clone();
                let viewer_reset = cx.entity();

                let reset_trigger = panel_action_button(
                    "scan-doc-reset-btn",
                    Some("scan-doc-reset-btn"),
                    t("scanCleanup.settingsBadges.reset"),
                    Some("ph:arrow-u-up-left"),
                    None,
                    theme.chrome,
                    theme.raised.hover,
                    theme.text,
                    gpui::transparent_black(),
                    wait.is_some(),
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
                            .debug_selector(|| "scan-doc-reset-changes".into())
                            .text_size(s(tokens::TEXT_SIZE_KICKER))
                            .line_height(relative(tokens::LINE_HEIGHT_BODY))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(
                                t("scanCleanup.settings.changedFromDefaults").replace(
                                    "{settings}",
                                    &changed_settings(options, strings)
                                        .into_iter()
                                        .map(|(_, text)| text)
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                ),
                            ),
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
                                    .control_states(theme.raised, false)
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
                                    .text_color(rgba(palette.text_inverted))
                                    .keyboard_control(*theme)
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

    /// The one Advanced section, on both tabs: settings that most scans never need. `changed`
    /// names what in it differs from the defaults, and the closed line says so.
    fn scan_advanced(
        &self,
        changed: &[String],
        strings: &Strings,
        cx: &mut Context<Self>,
    ) -> Disclosure {
        let viewer = cx.entity();
        let disclosure = Disclosure::new(
            "scan-advanced",
            strings.text("scanCleanup.advanced.title").to_owned(),
            self.scan.advanced_open,
            move |open, _, cx| {
                viewer.update(cx, |viewer, cx| {
                    viewer.scan_commit_active_numbers(cx);
                    viewer.scan.advanced_open = open;
                    cx.notify();
                });
            },
        )
        .caret_side(CaretSide::Trailing);
        match changed_note(changed, strings) {
            Some(note) => disclosure.note(note),
            None => disclosure,
        }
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
        let scope_pages = self.scan_scope_pages();
        let scope_overrides = self.scan_scope_overrides(options);
        let defaults = &options.page_override_defaults;

        let (records, current_record, current_size, run_active) =
            if let Some(shared) = self.shared() {
                let doc = shared.read(cx);
                let review = &doc.scan;
                let records = review.current(doc.generation).cloned();
                let record = records.as_deref().and_then(|r| r.page(page)).cloned();
                let size = review
                    .size_warnings(doc.generation)
                    .entry_for(page)
                    .cloned();
                let running = review.run.is_some() || review.has_queued_run();
                (records, record, size, running)
            } else {
                (None, None, None, false)
            };

        let wait = self.scan_geometry_wait(cx);
        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_10XL));

        // --- 1. Changed-here summary card with inline Reset Page ---
        let changed_fields = page_changed_fields(options, &scope_overrides, strings);
        if !changed_fields.is_empty() {
            let changed_text = fill(
                strings.text("scanCleanup.settings.changedHere"),
                &[("changes", changed_fields.join(", "))],
            );
            let reset_page_label = if scope_pages.len() >= 2 {
                fill(
                    strings.text("scanCleanup.settings.resetPages"),
                    &[("count", scope_pages.len().to_string())],
                )
            } else {
                t("scanCleanup.settings.resetPage")
            };
            let viewer_reset_page = cx.entity();
            root = root.child(
                div()
                    .id("scan-page-changed-banner")
                    .debug_selector(|| "scan-page-changed-banner".into())
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .px(s(tokens::SPACE_6XL))
                    .py(s(tokens::SPACE_4XL))
                    .gap_x(s(tokens::SPACE_3XL))
                    .gap_y(s(tokens::SPACE_XS))
                    .rounded(s(tokens::RADIUS_MD))
                    .bg(theme.elevated)
                    .child(
                        div()
                            .id("scan-page-changed-text")
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                            .text_color(theme.text)
                            .child(changed_text),
                    )
                    .child(
                        div()
                            .id("scan-page-reset-overrides")
                            .debug_selector(|| "scan-page-reset-overrides".into())
                            .role(Role::Button)
                            .aria_label(SharedString::from(reset_page_label.clone()))
                            .flex_none()
                            .rounded(s(tokens::RADIUS_XS))
                            .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary)
                            .whitespace_nowrap()
                            .when(wait.is_some(), |el| {
                                el.opacity(tokens::OPACITY_DISABLED)
                                    .a11y_synthetic_children(|tree| {
                                        tree.parent_node().set_disabled()
                                    })
                            })
                            .when(wait.is_none(), |el| {
                                el.map(crate::ui::navigation_cursor)
                                    .keyboard_control(*theme)
                                    .hover(|st| st.underline())
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(move |_, _, cx| {
                                        viewer_reset_page.update(cx, |viewer, cx| {
                                            viewer.scan_reset_page_overrides(cx);
                                        });
                                    })
                            })
                            .child(reset_page_label),
                    ),
            );
        }

        // --- 2. Page Findings (ScanCleanupPageFindings) ---
        if !is_multi {
            let current_findings = findings::for_page(
                options,
                page,
                current_record.as_ref(),
                current_size.as_ref(),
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

        let column = self.settings_column(scale);
        let stacked_rows = is_multi || column.stacked();

        // --- 3. Output override (matches Stable order: Output -> Layout -> Margins) ---
        if !lossless {
            let output_scope =
                resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override));
            let output_mixed = matches!(output_scope, ScopeValue::Mixed);
            let output_overridden = scope_overrides
                .iter()
                .any(|p| p.output_mode_override != defaults.output_mode_override);
            let default_output = defaults.output_mode_override;
            let viewer_out_reset = cx.entity();

            let inheriting_output = !output_mixed && page_override.output_mode_override.is_none();
            let page_output_helper = inheriting_output
                .then(|| {
                    if options.output_mode != OutputMode::Auto {
                        Some(fill(
                            strings.text("scanCleanup.pages.outputAllPagesUse"),
                            &[("mode", t(output_key(options.output_mode)))],
                        ))
                    } else if !is_multi {
                        current_record
                            .as_ref()
                            .and_then(|rec| rec.recommended)
                            .filter(|&mode| mode != OutputMode::Auto)
                            .or_else(|| self.scan_preview_output_mode(options, &page_override, cx))
                            .map(|mode| {
                                fill(
                                    strings.text("scanCleanup.pages.outputChosenForPage"),
                                    &[("mode", t(output_key(mode)))],
                                )
                            })
                    } else {
                        None
                    }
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
                    .child(panel::control(
                        select(
                            &handles.page_output,
                            "scan-page-output-select",
                            t("scanCleanup.output.pageLabel"),
                            cx,
                        )
                        .whole_label()
                        .fit_content()
                        .placeholder(mixed_label.clone()),
                    ))
                    .when_some(page_output_helper, |el, note| {
                        el.child(
                            div()
                                .id("scan-page-output-helper")
                                .debug_selector(|| "scan-page-output-helper".into())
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
            wait.is_none().then(|| -> ClickCallback {
                Box::new(move |_, _, cx| {
                    viewer_rot_reset.update(cx, |viewer, cx| {
                        viewer.scan_edit_scope(|p| p.rotate_to(default_rotation), cx);
                    });
                })
            }),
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
        .equal_widths(!stacked_rows)
        .disabled(wait.is_some())
        .on_change(move |next, _, cx| {
            if let Some(deg) = next {
                viewer_rot.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(|p| p.rotate_to(deg), cx);
                });
            }
        });
        let page_rotation_row = setting_row(
            stacked_rows,
            div()
                .debug_selector(|| "scan-page-rotation-label".into())
                .w_full()
                .min_w_0()
                .child(page_rotation_label)
                .into_any_element(),
            div()
                .id("scan-page-rotation-control")
                .debug_selector(|| "scan-page-rotation-control".into())
                .when_some(wait.clone(), |el, wait| el.app_tooltip(wait, ""))
                .when(stacked_rows, |el| el.w_full())
                .when(!stacked_rows, |el| el.flex_none().min_w(s(164.0)))
                .child(page_rotation_seg)
                .into_any_element(),
            scale,
        );

        let layout_section = div()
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
                                viewer.scan_edit_scope(|p| p.choose_layout(default_layout), cx);
                            });
                        })),
                        strings,
                        theme,
                        scale,
                    ))
                    .child(panel::control(
                        select(
                            &handles.page_layout,
                            "scan-page-layout-select",
                            t("scanCleanup.layout.label"),
                            cx,
                        )
                        .whole_label()
                        .fit_content()
                        .placeholder(mixed_label.clone()),
                    )),
            )
            .child(page_rotation_row);

        // What only a few pages need: the same Advanced section as on the Document tab.
        let mut advanced: Vec<AnyElement> = Vec::new();
        let mut advanced_changed = Vec::new();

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
            .disabled(wait.is_some());
            let skew_entry = div()
                .id("scan-page-skew-entry")
                .when_some(wait.clone(), |el, wait| el.app_tooltip(wait, ""))
                .child(skew_entry)
                .into_any_element();

            if scope_overrides
                .iter()
                .any(|p| p.manual_skew_degrees != defaults.manual_skew_degrees)
            {
                advanced_changed.push(t("scanCleanup.settings.manualSkew"));
            }
            advanced.push(auto_value_row(
                "scan-page-skew",
                t("scanCleanup.settings.manualSkew"),
                skew_state,
                Some(skew_entry),
                wait.clone(),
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

        // --- 5. Margins, and the content placement of Advanced ---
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
            true,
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
        let page_margins_link_btn = div()
            .debug_selector(|| "scan-page-margins-link".into())
            .child(
                IconButton::new(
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
                        viewer.scan_set_margins_linked(!viewer.scan.margins_linked, cx);
                    });
                }),
            );

        let page_margins_block: AnyElement = if margins_linked {
            let input_field = column.number(
                number_field(
                    &handles.page_margin_linked,
                    "scan-page-margin-all",
                    t("scanCleanup.margins.all"),
                    dec_label.clone(),
                    inc_label.clone(),
                    cx,
                )
                .unit_suffix(unit_mm),
            );
            let (label, control) = if stacked_rows {
                // The number needs the whole row, so the link stands beside the label.
                (
                    margins_heading(page_margins_label, page_margins_link_btn, scale),
                    input_field.into_any_element(),
                )
            } else {
                let control = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(tokens::SPACE_SM))
                    .child(input_field.width(s(panel::NUMBER_WIDTH)))
                    .child(page_margins_link_btn)
                    .into_any_element();
                (page_margins_label, control)
            };
            div()
                .id("scan-page-margins-group")
                .w_full()
                .min_w_0()
                .on_hover(cx.listener(|viewer, entered: &bool, _, cx| {
                    if viewer.scan.margin_boundary_visible != *entered {
                        viewer.scan.margin_boundary_visible = *entered;
                        cx.notify();
                    }
                }))
                .child(setting_row(stacked_rows, label, control, scale))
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
                        column.number(
                            number_field(
                                entity,
                                id,
                                t(side.margin_key()),
                                dec_label.clone(),
                                inc_label.clone(),
                                cx,
                            )
                            .unit_suffix(unit_mm.clone()),
                        ),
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
                .child(margins_heading(
                    page_margins_label,
                    page_margins_link_btn,
                    scale,
                ))
                .child(margin_side_grid(
                    [
                        make_side_cell(&handles.page_margin_top, "scan-page-margin-top", Side::Top),
                        make_side_cell(
                            &handles.page_margin_bottom,
                            "scan-page-margin-bottom",
                            Side::Bottom,
                        ),
                        make_side_cell(
                            &handles.page_margin_left,
                            "scan-page-margin-left",
                            Side::Left,
                        ),
                        make_side_cell(
                            &handles.page_margin_right,
                            "scan-page-margin-right",
                            Side::Right,
                        ),
                    ],
                    scale,
                ))
                .into_any_element()
        };

        let margins_section = div()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .child(page_margins_block);

        if options.match_page_size {
            let effective_scope = resolve_mixed(scope_overrides.iter().flat_map(|p| {
                Half::ALL.into_iter().map(|half| {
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
            let p_overridden = scope_overrides
                .iter()
                .any(|p| !p.placement_overrides.is_empty());
            let label = t("scanCleanup.settings.contentPlacement");
            let id_prefix = "scan-page-place-full";
            let viewer_p_reset = cx.entity();
            let viewer_p_choose = cx.entity();
            let choose_cb: AlignmentCallback = Arc::new(move |alignment, _, cx| {
                viewer_p_choose.update(cx, |viewer, cx| {
                    viewer.scan_edit_scope(
                        |p| {
                            for half in Half::ALL {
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

            if p_overridden {
                advanced_changed.push(label.clone());
            }
            advanced.push(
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
                            viewer_p_reset.update(cx, |viewer, cx| {
                                viewer.scan_edit_scope(
                                    |p| p.placement_overrides = Default::default(),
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
                        theme, scale, cx,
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
                    })
                    .into_any_element(),
            );
        }

        root = root.child(margins_section);

        // --- 6. Manual overrides section (divider on split pages / manual content boxes) ---
        let shown_split_page = self
            .scan_current_preview(cx)
            .filter(|shown| shown.outputs.len() > 1)
            .map(|shown| shown.key.page);
        let split_scope_values: Vec<_> = scope_pages
            .iter()
            .zip(scope_overrides.iter())
            .filter(|&(&p, own)| {
                let rec = records.as_deref().and_then(|r| r.page(p));
                page_is_effectively_split(options, own, rec, shown_split_page == Some(p))
            })
            .map(|(_, own)| own.manual_split)
            .collect();
        let divider_status = match resolve_mixed(split_scope_values) {
            ScopeValue::Uniform(Some(_)) => Some(t("scanCleanup.settings.movedByHand")),
            ScopeValue::Mixed => Some(t("scanCleanup.settings.mixed")),
            ScopeValue::Uniform(None) | ScopeValue::Empty => None,
        };
        let any_manual_crop = scope_overrides
            .iter()
            .any(|p| !p.manual_content_boxes.is_empty());

        if divider_status.is_some() || any_manual_crop {
            let mut manual_section = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(tokens::SPACE_10XL))
                .border_t_1()
                .border_color(theme.border)
                .gap(s(tokens::SPACE_3XL));
            if let Some(status_text) = divider_status {
                let viewer_split_reset = cx.entity();
                let find_auto_label = t("scanCleanup.settings.findAutomatically");
                manual_section = manual_section.child(
                    div()
                        .id("scan-page-split-row")
                        .debug_selector(|| "scan-page-split-row".into())
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .gap(s(tokens::SPACE_SM))
                        .child(
                            div()
                                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.strong)
                                .child(t("scanCleanup.settings.divider")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_baseline()
                                .justify_between()
                                .w_full()
                                .min_w_0()
                                .gap_x(s(tokens::SPACE_3XL))
                                .gap_y(s(tokens::SPACE_XS))
                                .child(
                                    div()
                                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                                        .text_color(theme.muted)
                                        .child(status_text),
                                )
                                .child(
                                    div()
                                        .id("scan-page-split-clear")
                                        .debug_selector(|| "scan-page-split-clear".into())
                                        .role(Role::Button)
                                        .aria_label(SharedString::from(find_auto_label.clone()))
                                        .rounded(s(tokens::RADIUS_XS))
                                        .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary)
                                        .whitespace_nowrap()
                                        .when(wait.is_some(), |el| {
                                            el.opacity(tokens::OPACITY_DISABLED)
                                                .a11y_synthetic_children(|tree| {
                                                    tree.parent_node().set_disabled()
                                                })
                                                .app_tooltip(wait.clone().unwrap_or_default(), "")
                                        })
                                        .when(wait.is_none(), |el| {
                                            el.map(crate::ui::navigation_cursor)
                                                .keyboard_control(*theme)
                                                .hover(|st| st.underline())
                                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                                    window.prevent_default()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    viewer_split_reset.update(cx, |viewer, cx| {
                                                        viewer.scan_edit_scope(
                                                            |p| p.manual_split = None,
                                                            cx,
                                                        );
                                                    });
                                                })
                                        })
                                        .child(find_auto_label),
                                ),
                        ),
                );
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
                    wait.clone(),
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

        // --- 7. Advanced, with the technical details of the page ---
        if !is_multi && let Some(record) = current_record.as_ref() {
            advanced.push(self.scan_technical_details(record, strings, theme, scale, cx));
        }
        // Toggling a page off can leave it on the stage. Name and submit the
        // single page still selected in the list. The top bar handles larger selections.
        if let &[target] = selected_pages.as_slice() {
            let viewer_clean = cx.entity();
            advanced.push(panel_action_button(
                "scan-page-cleanup",
                Some("scan-cleanuppage"),
                fill(
                    strings.text("scanCleanup.cleanUpPage"),
                    &[("page", target.to_string())],
                ),
                Some("ph:play"),
                None,
                theme.raised.on,
                theme.raised.on_hover,
                theme.primary,
                gpui::transparent_black(),
                run_active || self.scan_loading(cx) || options.page(target).excluded,
                move |_, _, cx| {
                    viewer_clean.update(cx, |viewer, cx| {
                        viewer.scan_start_run(Some(vec![target]), cx);
                    });
                },
                theme,
                scale,
            ));
        }
        if !advanced.is_empty() {
            root = root.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pt(s(tokens::SPACE_10XL))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        self.scan_advanced(&advanced_changed, strings, cx)
                            .children(advanced),
                    ),
            );
        }

        // --- 8. Use These Settings For (quiet row matching Advanced, 0px left edge) ---
        let apply_menu_open = handles.apply_scope_menu.read(cx).is_open();
        let apply_bounds = handles.apply_scope_bounds.clone();
        let viewer_apply_menu = cx.entity();
        let apply_label = t("scanCleanup.settings.applyThisPageTo");
        let hover_fg = theme.strong;
        let apply_trigger = div()
            .id("scan-page-apply-scope-btn")
            .debug_selector(|| "scan-page-apply-scope-btn".into())
            .role(Role::Button)
            .aria_label(SharedString::from(apply_label.clone()))
            .aria_expanded(apply_menu_open)
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .min_h(s(tokens::CONTROL_HEIGHT_XS))
            .py(s(tokens::SPACE_XS))
            .gap(s(tokens::SPACE_SM))
            .rounded(s(tokens::RADIUS_XS))
            .text_color(if wait.is_some() {
                theme.muted
            } else if apply_menu_open {
                theme.strong
            } else {
                theme.text
            })
            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .map(|el| match wait.clone() {
                Some(wait) => el
                    .opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    .app_tooltip(wait, ""),
                None => el
                    .keyboard_control(*theme)
                    .hover(move |st| st.text_color(hover_fg))
                    .on_click(move |_, window, cx| {
                        viewer_apply_menu.update(cx, |viewer, cx| {
                            viewer.scan_open_apply_scope_menu(window, cx);
                        });
                    }),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .child(apply_label),
            )
            .child(
                svg()
                    .path("ph:caret-down")
                    .size(s(tokens::ICON_SIZE_XS))
                    .flex_none()
                    .text_color(theme.dimmed),
            )
            .child(
                canvas(
                    move |bounds, _, _| apply_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        let footer = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pt(s(tokens::SPACE_10XL))
            .border_t_1()
            .border_color(theme.border)
            .child(apply_trigger);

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
        let palette = crate::ui::contrast::palette(dark);
        let amber: Hsla = rgba(palette.warning_ink).into();
        let wait = self.scan_geometry_wait(cx);

        let mut card = div()
            .id("scan-page-findings-card")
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
                actions_row = actions_row.child(
                    div()
                        .id(SharedString::from(format!(
                            "scan-finding-answer-{idx}-{a_idx}"
                        )))
                        .debug_selector(move || format!("scan-finding-answer-{idx}-{a_idx}"))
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
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .map(|el| match wait.clone() {
                            Some(wait) => el
                                .opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                                .app_tooltip(wait, ""),
                            None => el
                                .keyboard_control(*theme)
                                .control_states(theme.raised, false)
                                .on_click(move |_, window, cx| {
                                    viewer_ans.update(cx, |viewer, cx| {
                                        viewer.scan_apply_finding_answer(answer, window, cx);
                                    });
                                }),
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
                                .id(("scan-page-finding", idx))
                                .message(Voice::Status, format!("{title}. {body}"))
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
                            .heading(3)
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

    #[cfg(test)]
    pub(crate) fn scan_margin_field_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::field::Field> {
        self.toggle_scan(window, cx);
        let _ = self.ensure_scan_controls_ui(cx);
        self.scan
            .controls_ui
            .as_ref()
            .expect("scan controls ui")
            .doc_margin_linked
            .read(cx)
            .field()
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::settings::PageOverride;
    use crate::scan::settings::Split;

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
            alternate_view: false,
        }
    }

    #[test]
    fn a_reset_names_every_changed_setting_in_every_language() {
        let mut options = Options {
            output_mode: OutputMode::Bw,
            thickness: 2,
            crop: false,
            margins_mm: Margins {
                left_mm: 7.5,
                ..Margins::default()
            },
            ..Options::default()
        };
        options.page_overrides.insert(3, PageOverride::default());
        options.page_override_defaults.rotation_degrees = 90;
        for language in 0..crate::shell::catalog::LANGUAGES.len() {
            let strings = Strings::new(language);
            assert!(changed_settings(&Options::default(), &strings).is_empty());
            let changed = changed_settings(&options, &strings);
            assert_eq!(changed.len(), 6, "{changed:?}");
            assert!(
                changed
                    .iter()
                    .all(|(_, text)| !text.contains('{') && !text.contains("scanCleanup.")),
                "{changed:?}"
            );
        }
        let changed = changed_settings(&options, &Strings::default());
        assert_eq!(
            changed
                .iter()
                .map(|(place, text)| (*place, text.as_str()))
                .collect::<Vec<_>>(),
            [
                (Place::Advanced, "Rotation: 90°"),
                (Place::AdvancedImages, "B&W ink: +2"),
                (Place::Advanced, "Crop each page to its content is off"),
                (Place::Shown, "Margins: L 7.5 / T 5 / R 5 / B 5 mm"),
                (Place::Shown, "Output: Black and white"),
                (Place::Shown, "Page overrides: 1"),
            ]
        );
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

    #[gpui::test]
    fn workspace_keys_do_not_activate_hidden_settings_rows(cx: &mut gpui::TestAppContext) {
        use gpui::Keystroke;

        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-no-hidden-cursor", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_edit(
                    |o| {
                        o.crop = false;
                        o.edit_page(1, |p| p.rotate_to(90));
                    },
                    cx,
                );
                // Reopen so the workspace root owns keyboard focus on the Document tab.
                viewer.close_scan(window, cx);
                viewer.toggle_scan(window, cx);
                assert!(viewer.scan_focused(window));
            });
        });

        let press = |spec: &'static str, cx: &mut gpui::VisualTestContext| {
            let keystroke = Keystroke::parse(spec).unwrap();
            let event = gpui::KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: false,
            };
            cx.update(|window, cx| view.update(cx, |v, cx| v.scan_key(&event, window, cx)))
        };

        // End + Enter must not reset page 1's override behind the Document tab.
        assert!(press("end", cx));
        cx.read(|cx| assert_eq!(view.read(cx).scan.page, 4));
        assert!(!press("enter", cx));
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.page(1).rotation_degrees, 90);
            assert!(!opts.crop);
        });

        // Home + Enter must not invoke a hidden Back action.
        assert!(press("home", cx));
        cx.read(|cx| assert_eq!(view.read(cx).scan.page, 1));
        assert!(!press("enter", cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.scan_open());
            assert_eq!(viewer.scan_options(cx).page(1).rotation_degrees, 90);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn apply_this_page_to_uses_menu_with_disabled_selected_for_single_page(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-apply-scope-menu", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.settings_tab = SettingsTab::Page;
                viewer.scan_edit(|o| o.edit_page(1, |p| p.rotate_to(90)), cx);
                let strings = cx.global::<Settings>().active.strings.clone();
                let single_entries = apply_scope_menu_entries(false, &strings);
                assert!(
                    single_entries
                        .iter()
                        .all(|e| !matches!(e, MenuEntry::Label(_))),
                    "Use These Settings For menu must have no heading"
                );
                assert_eq!(
                    single_entries.len(),
                    3,
                    "Selected Pages must be omitted rather than grayed out when <2 pages selected"
                );
                viewer.scan_open_apply_scope_menu(window, cx);
                let ui = viewer.scan.controls_ui.as_ref().expect("controls ui");
                let menu = ui.apply_scope_menu.read(cx);
                assert!(menu.is_open());
                assert_eq!(
                    menu.values(),
                    &[CopyScope::All, CopyScope::FromHere, CopyScope::EveryOther]
                );
            });
        });

        // Choosing All from the menu copies page 1's rotation to every page.
        cx.update(|window, cx| {
            let menu = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .apply_scope_menu
                .clone();
            menu.update(cx, |menu, cx| {
                cx.emit(MenuChosen(CopyScope::All));
                menu.close(window, cx);
            });
        });
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.page_override_defaults.rotation_degrees, 90);
            assert!(opts.page_overrides.is_empty());
        });

        // With 2 selected pages, Selected becomes enabled in the menu.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_select_page(
                    2,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    cx,
                );
                viewer.scan_open_apply_scope_menu(window, cx);
                let ui = viewer.scan.controls_ui.as_ref().expect("controls ui");
                let menu = ui.apply_scope_menu.read(cx);
                assert!(menu.is_open());
                assert_eq!(
                    menu.values(),
                    &[
                        CopyScope::All,
                        CopyScope::Selected,
                        CopyScope::FromHere,
                        CopyScope::EveryOther
                    ]
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn document_choices_reach_inherited_fields_after_copy_to_all(cx: &mut gpui::TestAppContext) {
        use crate::scan::preferences::{DocumentWrite, FileId, load, write_document};
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-copy-all-doc-reconcile", cx);
        let (layout, margin, output) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let ui = viewer.ensure_scan_controls_ui(cx);
                viewer.scan_edit(
                    |o| {
                        o.edit_page(1, |p| {
                            p.rotate_to(90);
                            p.layout_override = PageLayout::KeepLeft;
                            p.margins_mm = Some(Margins::all(15.));
                            p.output_mode_override = Some(OutputMode::Bw);
                        })
                    },
                    cx,
                );
                viewer.scan_copy_page_to_scope(CopyScope::All, cx);
                viewer.scan_edit(
                    |o| {
                        o.edit_page(2, |p| p.manual_skew_degrees = Some(2.));
                        o.edit_page(3, |p| {
                            p.layout_override = PageLayout::KeepRight;
                            p.margins_mm = Some(Margins::all(20.));
                            p.output_mode_override = Some(OutputMode::Grayscale);
                        });
                    },
                    cx,
                );
                (ui.doc_layout, ui.doc_margin_linked, ui.doc_output)
            })
        });

        let before = cx.read(|cx| view.read(cx).scan_options(cx));
        assert_eq!(before.page(2).layout_override, PageLayout::KeepLeft);
        assert_eq!(before.page(2).output_mode_override, Some(OutputMode::Bw));
        cx.update(|_, cx| {
            layout.update(cx, |_, cx| cx.emit(SelectChanged(LayoutMode::ForceSingle)))
        });
        let single = cx.read(|cx| view.read(cx).scan_options(cx));
        cx.update(|_, cx| margin.update(cx, |_, cx| cx.emit(NumberCommitted(Some(8.)))));
        let resized = cx.read(|cx| view.read(cx).scan_options(cx));
        cx.update(|_, cx| {
            output.update(cx, |_, cx| cx.emit(SelectChanged(DocOutputChoice::Color)))
        });
        let after = cx.read(|cx| view.read(cx).scan_options(cx));
        assert_eq!(after.layout_mode, LayoutMode::ForceSingle);
        assert_eq!(after.margins_mm, Margins::all(8.));
        assert_eq!(after.output_mode, OutputMode::Color);
        assert!(!after.preserve_original_quality);
        for page in [2, 1] {
            let p = after.page(page);
            assert_eq!(
                (p.layout_override, p.margins_mm, p.output_mode_override),
                (PageLayout::Auto, None, None),
                "page {page}"
            );
            assert_eq!(p.rotation_degrees, 90);
        }
        assert_eq!(after.page(2).manual_skew_degrees, Some(2.));
        assert_eq!(after.page(3), before.page(3));

        for (redo, states) in [
            (false, [&resized, &single, &before]),
            (true, [&single, &resized, &after]),
        ] {
            for expected in states {
                cx.update(|_, cx| view.update(cx, |v, cx| v.scan_step(redo, cx)));
                assert_eq!(&cx.read(|cx| view.read(cx).scan_options(cx)), expected);
            }
        }
        let path = dir.join("sample.pdf");
        let document = DocumentWrite {
            review: "test".into(),
            file: FileId::of(&path).unwrap(),
            path,
            sha256: None,
            content: None,
            options: after.clone(),
            base: None,
        };
        let stored = write_document(&dir, &document, 1.).unwrap().unwrap();
        assert_eq!(
            load(&dir, 2.).unwrap().document_options(&stored.sha256),
            Some(after)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_placement_applies_to_all_halves_across_selected_sheets(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-placement-all-halves", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_edit(
                    |o| {
                        o.match_page_size = true;
                        o.page_alignment = Alignment::Center;
                        o.edit_page(1, |p| p.layout_override = PageLayout::Single);
                        o.edit_page(2, |p| p.layout_override = PageLayout::Spread);
                    },
                    cx,
                );
                // Select page 1 (leader, single) and page 2 (spread).
                viewer.scan_select_page(1, Modifiers::default(), cx);
                viewer.scan_select_page(
                    2,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    cx,
                );
                viewer.scan.page = 1;
                viewer.scan.settings_tab = SettingsTab::Page;
                viewer.scan.advanced_open = true;
                let handles = viewer.ensure_scan_controls_ui(cx);
                handles
                    .page_placement_popover
                    .update(cx, |p, cx| p.open(window, cx));
            });
        });
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let top_left = cx
            .debug_bounds("scan-page-place-full-anchor-0-0")
            .expect("TopLeft anchor cell in Page placement popover");
        cx.simulate_click(top_left.center(), Modifiers::none());
        cx.run_until_parked();

        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            for page in [1, 2] {
                let p = opts.page(page);
                assert_eq!(
                    p.placement_overrides.full,
                    Some(Alignment::TopLeft),
                    "page {page} full"
                );
                assert_eq!(
                    p.placement_overrides.left,
                    Some(Alignment::TopLeft),
                    "page {page} left"
                );
                assert_eq!(
                    p.placement_overrides.right,
                    Some(Alignment::TopLeft),
                    "page {page} right"
                );
            }
        });

        // Reset clears all halves across all selected sheets.
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let reset = cx
            .debug_bounds("scan-page-place-full-reset")
            .expect("Reset placement button");
        cx.simulate_click(reset.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            for page in [1, 2] {
                assert!(
                    opts.page(page).placement_overrides.is_empty(),
                    "page {page} placement overrides should be cleared"
                );
            }
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn linked_margins_sync_side_fields_and_relinking_equalizes_to_top(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-linked-margins", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let _ = viewer.ensure_scan_controls_ui(cx);
            });
        });
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.run_until_parked();

        // 1. Document linked commit to 15 -> side fields must update to 15, stepping + gives 16.
        cx.update(|window, cx| {
            let linked = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .doc_margin_linked
                .clone();
            linked.update(cx, |f, cx| {
                f.set_value(Some(15.0), Some(window), cx);
                cx.emit(NumberCommitted(Some(15.0)));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let top = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .doc_margin_top
                .clone();
            assert_eq!(top.read(cx).value(), Some(15.0));
            top.update(cx, |f, cx| f.step_by(1.0, window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(view.read(cx).scan_options(cx).margins_mm.top_mm, 16.0);
        });

        // 2. Relinking unequal document margins (16/15/15/15) equalizes all sides to Top (16).
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan.margins_linked = false;
                v.scan.settings_tab = SettingsTab::Document;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let doc_link = cx
            .debug_bounds("scan-doc-margins-link")
            .expect("doc margins link button");
        cx.simulate_click(doc_link.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert!(view.read(cx).scan.margins_linked);
            assert_eq!(opts.margins_mm, Margins::all(16.0));
            let ui = view.read(cx).scan.controls_ui.as_ref().unwrap();
            assert_eq!(ui.doc_margin_linked.read(cx).value(), Some(16.0));
        });

        // 3. Page tab linked commit to 10 -> side fields must update to 10, stepping + gives 11.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan.settings_tab = SettingsTab::Page;
                let _ = v.ensure_scan_controls_ui(cx);
            });
            let linked = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_margin_linked
                .clone();
            linked.update(cx, |f, cx| {
                f.set_value(Some(10.0), Some(window), cx);
                cx.emit(NumberCommitted(Some(10.0)));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let top = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_margin_top
                .clone();
            assert_eq!(top.read(cx).value(), Some(10.0));
            top.update(cx, |f, cx| f.step_by(1.0, window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                view.read(cx)
                    .scan_options(cx)
                    .page(1)
                    .margins_mm
                    .unwrap()
                    .top_mm,
                11.0
            );
        });

        // 4. Relinking unequal Page 1 margins (11/10/10/10) equalizes Page 1 to 11, leaving Document at 16.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan.margins_linked = false;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let page_link = cx
            .debug_bounds("scan-page-margins-link")
            .expect("page margins link button");
        cx.simulate_click(page_link.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.margins_mm, Margins::all(16.0));
            assert_eq!(opts.page(1).margins_mm, Some(Margins::all(11.0)));
            let ui = view.read(cx).scan.controls_ui.as_ref().unwrap();
            assert_eq!(ui.page_margin_linked.read(cx).value(), Some(11.0));
        });

        // 5. Heterogeneous multi-page selection does not collapse distinct pages on relink.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit(
                    |o| {
                        o.edit_page(2, |p| {
                            p.margins_mm = Some(Margins {
                                top_mm: 7.0,
                                right_mm: 9.0,
                                bottom_mm: 5.0,
                                left_mm: 5.0,
                            });
                        });
                    },
                    cx,
                );
                v.scan_select_page(
                    2,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    cx,
                );
                v.scan.margins_linked = false;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let page_link = cx
            .debug_bounds("scan-page-margins-link")
            .expect("page margins link button");
        cx.simulate_click(page_link.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.page(1).margins_mm, Some(Margins::all(11.0)));
            assert_eq!(
                opts.page(2).margins_mm,
                Some(Margins {
                    top_mm: 7.0,
                    right_mm: 9.0,
                    bottom_mm: 5.0,
                    left_mm: 5.0,
                })
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn check_crop_shows_cleaned_crop_and_compare_hold_clears_on_blur(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::scan::job::{
            MatchedSizeReview, SizeReviewAxes, SizeReviewRole, matched_size_signature,
        };
        use crate::scan::settings::PageLayout;
        use crate::viewport::scan::{PreviewViewMode, ZoneToolMode};

        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-check-crop-compare", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let _ = viewer.ensure_scan_controls_ui(cx);
            });
        });
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.run_until_parked();

        // 1. Check crop from Original + Zone Editor switches back to Cleaned, closes zones,
        // highlights the target half, and returns focus to the scan workspace.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit(
                    |o| o.edit_page(1, |p| p.layout_override = PageLayout::Spread),
                    cx,
                );
                let shared = v.shared().cloned().unwrap();
                shared.update(cx, |doc, cx| {
                    let sig = matched_size_signature(&doc.scan.options);
                    doc.scan.record_matched_size_review(
                        doc.generation,
                        sig,
                        MatchedSizeReview {
                            settled: true,
                            target_width_points: Some(612.0),
                            target_height_points: Some(792.0),
                            reference_width_points: Some(500.0),
                            reference_height_points: Some(700.0),
                            width_driver: None,
                            height_driver: None,
                            original_papers: Default::default(),
                            cropped_margin_scale: None,
                            total_count: 1,
                            entries: vec![MatchedSizeEntry {
                                page: 1,
                                half: Half::Right,
                                role: SizeReviewRole::SetsSize,
                                axes: SizeReviewAxes::Width,
                                width_points: 612.0,
                                height_points: 792.0,
                            }],
                        },
                    );
                    cx.notify();
                });
                v.scan.settings_tab = SettingsTab::Page;
                v.scan.preview_view_mode = PreviewViewMode::Original;
                v.scan.zone_editing = true;
                v.scan.zone_mode = ZoneToolMode::Picture;
                v.scan.compare_original_held = true;
                window.blur(cx);
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let check_crop_btn = cx
            .debug_bounds("scan-finding-answer-0-0")
            .expect("Check crop button");
        cx.simulate_click(check_crop_btn.center(), Modifiers::none());
        cx.run_until_parked();

        cx.update(|window, cx| {
            let v = view.read(cx);
            assert_eq!(v.scan.preview_view_mode, PreviewViewMode::Original);
            assert!(!v.scan.zone_editing);
            assert_eq!(v.scan.zone_mode, ZoneToolMode::Off);
            assert!(!v.scan.compare_original_held);
            assert_eq!(v.scan.crop_focus, Some(Half::Right));
            assert!(v.scan_focused(window));
        });

        let hold_c = |cx: &mut gpui::VisualTestContext| {
            let event = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("c").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            cx.update(|window, cx| {
                assert!(view.update(cx, |v, cx| v.scan_key(&event, window, cx)));
                assert!(view.read(cx).scan.compare_original_held);
            });
        };

        // 2. Focus blur clears held Original comparison.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        hold_c(cx);
        cx.update(|window, cx| window.blur(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).scan.compare_original_held));

        // 3. Tab/pane hide clears held Original comparison.
        cx.update(|window, cx| {
            let focus = view.read(cx).scan.focus.clone().unwrap();
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
        });
        hold_c(cx);
        cx.update(|_, cx| view.update(cx, |v, _| v.set_pane_visible(false)));
        cx.read(|cx| assert!(!view.read(cx).scan.compare_original_held));

        // 4. Key-up clears held Original comparison even when Viewer focus (not scan focus) holds it.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_pane_visible(true);
                window.focus(&v.focus, cx);
            });
            window.draw(cx).clear(cx);
        });
        hold_c(cx);
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("c").unwrap(),
        });
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).scan.compare_original_held));

        // 5. Window deactivation clears held Original comparison.
        cx.update(|window, _| assert!(window.is_window_active()));
        hold_c(cx);
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| assert!(!window.is_window_active()));
        cx.read(|cx| assert!(!view.read(cx).scan.compare_original_held));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_follows_page_move_drops_gestures_and_rejects_stale_preview_generation(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::pages::PageMap;
        use crate::viewport::scan::{Area, Drag, Grip, Key, Rendered};

        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-follow-page-move", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan_select_page(2, Modifiers::none(), cx);
                v.scan_select_page(
                    4,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                    cx,
                );
                v.scan.page = 2;
                v.scan.anchor = Some(2);
                let generation = v.shared().unwrap().read(cx).generation;
                let frame = image::Frame::new(image::RgbaImage::from_pixel(
                    2,
                    2,
                    image::Rgba([255, 255, 255, 255]),
                ));
                let img = Arc::new(gpui::RenderImage::new(vec![frame]));
                v.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 2,
                        settings: String::new(),
                        records: 0,
                        generation,
                    },
                    original: img,
                    turned: (2, 2),
                    rotation: 0,
                    outputs: Vec::new(),
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                v.scan.drag = Some(Drag {
                    source: v.scan.shown_rendered().unwrap().clone(),
                    image: Default::default(),
                    half: Half::Full,
                    grip: Grip::Move,
                    start: gpui::point(px(0.), px(0.)),
                    from: Area {
                        x: 0.1,
                        y: 0.1,
                        w: 0.5,
                        h: 0.5,
                    },
                    now: Area {
                        x: 0.2,
                        y: 0.2,
                        w: 0.5,
                        h: 0.5,
                    },
                });
                assert!(v.scan_current_preview(cx).is_some());

                // Another pane bumps the shared generation by moving page 2 (0-based 1) to page 3 (0-based 2).
                v.shared().unwrap().update(cx, |doc, _| doc.generation += 1);
                // Old preview must be rejected immediately before reopen finishes.
                assert!(v.scan_current_preview(cx).is_none());

                let move_map = PageMap::move_pages(4, &[1], 3).unwrap();
                v.scan_follow_pages(&Ok(Some(move_map)), 4, cx);
                assert_eq!(v.scan.page, 3);
                assert_eq!(
                    v.scan.selected.iter().copied().collect::<Vec<_>>(),
                    vec![3, 4]
                );
                assert_eq!(v.scan.anchor, Some(3));
                assert!(v.scan.drag.is_none());

                // Deleting the leader (page 3) moves leader to nearest surviving page (new page 3 = old 4).
                let del_leader = PageMap::delete(4, &[2]).unwrap();
                v.scan_follow_pages(&Ok(Some(del_leader)), 3, cx);
                assert_eq!(v.scan.page, 3);
                assert_eq!(v.scan.selected.iter().copied().collect::<Vec<_>>(), vec![3]);

                // Deleting the last page when leader is on it clamps leader to nearest surviving page (2).
                let del_last = PageMap::delete(3, &[2]).unwrap();
                v.scan_follow_pages(&Ok(Some(del_last)), 2, cx);
                assert_eq!(v.scan.page, 2);
                assert_eq!(v.scan.selected.iter().copied().collect::<Vec<_>>(), vec![2]);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn uncommitted_scan_number_commits_before_run_page_change_and_tab_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-uncommitted-numbers", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.settings_tab = SettingsTab::Page;
                let _ = v.ensure_scan_controls_ui(cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // 1. Type 2.5 into Page 1 skew without pressing Enter/blur, then click Page 2.
        cx.update(|window, cx| {
            let skew = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_skew
                .clone();
            let typed_skew = "2.5";
            skew.update(cx, |n, cx| {
                n.field()
                    .update(cx, |f, cx| f.sync_text(typed_skew, false, Some(window), cx));
            });
            view.update(cx, |v, cx| v.scan_select_page(2, Modifiers::none(), cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.page(1).manual_skew_degrees, Some(2.5));
            assert_eq!(opts.page(2).manual_skew_degrees, None);
        });

        // 2. Type 11 into Page 2 margin without pressing Enter/blur, then switch to Document tab.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let margin = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_margin_linked
                .clone();
            margin.update(cx, |n, cx| {
                n.field()
                    .update(cx, |f, cx| f.sync_text("11", false, Some(window), cx));
            });
            view.update(cx, |v, cx| {
                v.scan_commit_active_numbers(cx);
                v.scan.settings_tab = SettingsTab::Document;
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let opts = view.read(cx).scan_options(cx);
            assert_eq!(opts.page(2).margins_mm, Some(Margins::all(11.0)));
        });

        // 3. Type 14 into Document margin without Enter/blur, then invoke Run.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let margin = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .doc_margin_linked
                .clone();
            margin.update(cx, |n, cx| {
                n.field()
                    .update(cx, |f, cx| f.sync_text("14", false, Some(window), cx));
            });
            view.update(cx, |v, cx| v.scan_start_run(None, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                view.read(cx).scan_options(cx).margins_mm,
                Margins::all(14.0)
            );
        });

        // 4. Escape (revert) still discards an uncommitted edit.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scan.settings_tab = SettingsTab::Page;
                v.scan_select_page(1, Modifiers::none(), cx);
            });
            window.draw(cx).clear(cx);
            let skew = view
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_skew
                .clone();
            let discarded_skew = "4.0";
            skew.update(cx, |n, cx| {
                n.field().update(cx, |f, cx| {
                    f.sync_text(discarded_skew, false, Some(window), cx)
                });
                n.revert(window, cx);
            });
            view.update(cx, |v, cx| v.scan_select_page(2, Modifiers::none(), cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                view.read(cx).scan_options(cx).page(1).manual_skew_degrees,
                Some(2.5)
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_rail_paint_retires_closing_tile_caches(cx: &mut gpui::TestAppContext) {
        use crate::tiles::{TileKey, Tiles};

        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-retire-closing", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                let mut closing = Tiles::default();
                let key = TileKey {
                    document: 99,
                    revision: Arc::from("rev-old"),
                    appearance: 0,
                    page: 1,
                    rotation: 0,
                    scale: 1.0_f64.to_bits(),
                    raster: (64, 64),
                    rect: [0, 0, 64, 64],
                };
                let img = crate::viewport::page_picture(image::RgbaImage::from_pixel(
                    2,
                    2,
                    image::Rgba([255, 255, 255, 255]),
                ))
                .unwrap();
                assert!(closing.insert_cached_thumbnail(key.clone(), img, &mut v.ledger));
                closing.painted(&key, &mut v.ledger);
                closing.close(&mut v.ledger);
                assert!(closing.draining() > 0);
                v.closing.push(closing);
            });
        });

        // Two scan frames advance and drop the closing tile cache via Viewer::retire_painted_tiles.
        for _ in 0..3 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
        cx.read(|cx| {
            assert!(
                view.read(cx).closing.is_empty(),
                "scan rail paint must drain viewer.closing caches"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn restoring_a_review_offers_navigation_before_edits(cx: &mut gpui::TestAppContext) {
        use crate::scan::review::LoadState;
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-review-wait", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_scan(window, cx)));
        cx.run_until_parked();
        crate::viewport::NO_LOADING_INDICATORS.set(true);
        for (step, state) in [
            LoadState::Loading,
            LoadState::Failed,
            LoadState::Failed,
            LoadState::Loaded,
        ]
        .into_iter()
        .enumerate()
        {
            let ready = state == LoadState::Loaded;
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.shared().unwrap().clone().update(cx, |doc, _| {
                        doc.start_scan_review((!ready).then(|| ("digest".into(), "{}".into())), "");
                        doc.scan.load_state = state;
                    });
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("scan-row-label-1").is_some());
            if state == LoadState::Loading {
                assert!(cx.debug_bounds("scan-review-wait").is_none());
                crate::viewport::NO_LOADING_INDICATORS.set(false);
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer
                            .scan_choices_loading
                            .force_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
            }
            assert_eq!(cx.debug_bounds("scan-review-wait").is_some(), !ready);
            for control in ["scan-doc-reading-order-2", "scan-page-exclude-1"] {
                assert_eq!(
                    cx.debug_bounds(control).is_some(),
                    ready,
                    "{state:?} {control}"
                );
            }
            if state == LoadState::Failed {
                let revision = |cx: &mut gpui::VisualTestContext| {
                    cx.read(|cx| {
                        view.read(cx)
                            .shared()
                            .unwrap()
                            .read(cx)
                            .scan
                            .state_revision()
                    })
                };
                let before = revision(cx);
                let retry = cx.debug_bounds("scan-retry").unwrap();
                if step == 1 {
                    cx.simulate_click(retry.center(), gpui::Modifiers::none());
                } else {
                    cx.update(|window, cx| {
                        let handle = view
                            .read(cx)
                            .scan
                            .toolbar_focus
                            .as_ref()
                            .unwrap()
                            .inline_retry
                            .clone();
                        window.focus(&handle, cx);
                    });
                    let keystroke = gpui::Keystroke::parse("enter").unwrap();
                    cx.simulate_event(gpui::KeyDownEvent {
                        keystroke: keystroke.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    });
                    cx.simulate_event(gpui::KeyUpEvent { keystroke });
                }
                cx.run_until_parked();
                assert_ne!(revision(cx), before);
            }
        }
        for control in ["scan-doc-reading-order-2", "scan-page-exclude-1"] {
            let pos = cx.debug_bounds(control).unwrap().center();
            cx.simulate_click(pos, gpui::Modifiers::none());
            cx.run_until_parked();
        }
        let options = cx.read(|cx| view.read(cx).scan_options(cx));
        assert!(options.page(1).excluded);
        assert_eq!(
            options.reading_order,
            crate::scan::settings::ReadingOrder::Rtl
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_image_only_notice_opens_one_details_popover_by_mouse_or_keyboard(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-notice", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_scan(window, cx)));
        cx.run_until_parked();
        let redraw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        redraw(cx);
        let trigger = cx.debug_bounds("scan-output-details-btn").unwrap();
        let focus = cx.read(|cx| {
            view.read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .output_info_focus
                .clone()
        });
        cx.update(|window, cx| {
            let strings = &cx.global::<Settings>().active.strings;
            let name = format!(
                "{} {}",
                strings.text("scanCleanup.imageOnly"),
                strings.text("scanCleanup.details")
            );
            let nodes = crate::ui::a11y_nodes(window);
            assert_eq!(
                nodes
                    .values()
                    .filter(|n| {
                        n["aria"]["role"] == "Button"
                            && n["aria"]["label"].as_str() == Some(name.as_str())
                    })
                    .count(),
                1
            );
        });
        // Press the icon, not the old Details link at the end of the text.
        let icon = gpui::point(trigger.left() + px(5.), trigger.top() + px(6.));
        cx.simulate_mouse_move(icon, None, Modifiers::none());
        cx.executor()
            .advance_clock(crate::ui::TOOLTIP_DELAY + std::time::Duration::from_millis(50));
        redraw(cx);
        assert!(cx.debug_bounds("app-tooltip-body").is_some());
        cx.simulate_click(icon, Modifiers::none());
        redraw(cx);
        let content = "scan-output-info-popover-content";
        assert!(cx.debug_bounds(content).is_some());
        cx.simulate_keystrokes("escape");
        redraw(cx);
        assert!(cx.debug_bounds(content).is_none());

        cx.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, Modifiers::none());
        // Escape restores focus. Leave the trigger before tabbing back to it.
        cx.simulate_keystrokes("shift-tab");
        assert!(!cx.update(|window, _| focus.is_focused(window)));
        cx.simulate_keystrokes("tab");
        assert!(cx.update(|window, _| focus.is_focused(window)));
        redraw(cx);
        assert!(cx.debug_bounds("app-tooltip-body").is_some());
        for key in ["enter", "space"] {
            cx.simulate_keystrokes(key);
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
            });
            redraw(cx);
            assert!(cx.debug_bounds(content).is_some(), "{key}");
            cx.simulate_keystrokes("escape");
            redraw(cx);
            assert!(cx.debug_bounds(content).is_none());
            assert!(cx.update(|window, _| focus.is_focused(window)));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_panel_keeps_rare_settings_in_advanced_and_says_what_changed_there(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-advanced", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_scan(window, cx)));
        let redraw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        redraw(cx);

        // As opened: the reading order of the layout and the margins, nothing changed to speak of.
        for shown in ["scan-doc-reading-order-0", "scan-doc-margins-label"] {
            assert!(cx.debug_bounds(shown).is_some(), "{shown}");
        }
        assert!(cx.debug_bounds("scan-doc-rotation-control").is_none());
        assert!(cx.debug_bounds("scan-advanced-note").is_none());

        // A changed margin is in sight and needs no note. A changed rotation is not.
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit(|o| o.margins_mm = Margins::all(9.0), cx)
            });
        });
        redraw(cx);
        assert!(cx.debug_bounds("scan-advanced-note").is_none());
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit(|o| o.edit_all_pages(|p| p.rotate_to(90)), cx);
            });
        });
        redraw(cx);
        let note = cx.debug_bounds("scan-advanced-note").unwrap();
        let trigger = cx.debug_bounds("scan-advanced-trigger").unwrap();
        assert!(note.top() >= trigger.bottom());

        // Open, the settings speak for themselves.
        cx.simulate_click(trigger.center(), Modifiers::none());
        redraw(cx);
        assert!(cx.debug_bounds("scan-doc-rotation-control").is_some());
        assert!(cx.debug_bounds("scan-advanced-note").is_none());

        // A setting that lossless output does not use is not announced there.
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan.advanced_open = false;
                v.scan_edit(
                    |o| {
                        o.edit_all_pages(|p| p.rotate_to(0));
                        o.thickness = 2;
                    },
                    cx,
                );
            });
        });
        redraw(cx);
        assert!(cx.debug_bounds("scan-advanced-note").is_some());
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit(|o| o.preserve_original_quality = true, cx);
            });
        });
        redraw(cx);
        assert!(cx.debug_bounds("scan-advanced-note").is_none());

        // The correction of one page stays in sight, with the section closed.
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan.settings_tab = SettingsTab::Page;
                cx.notify();
            });
        });
        redraw(cx);
        assert!(cx.debug_bounds("scan-page-rotation-control").is_some());
        assert!(cx.debug_bounds("scan-advanced-trigger").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_settings_labels_are_never_cut_from_100_to_150_percent_scale(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-labels-scale-100-150", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.advanced_open = true;
                v.scan.settings_width = super::super::SETTINGS_WIDTH_DEFAULT;
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        use crate::shell::catalog::{Strings, language};
        for locale in ["en", "de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"] {
            let strings = Strings::new(language(locale));
            for scale in [1.0_f32, 1.25, 1.5] {
                cx.update(|window, cx| {
                    cx.global_mut::<Settings>().active.strings = strings.clone();
                    cx.global_mut::<Settings>()
                        .active
                        .set_scale_override_for_test(Some(scale));
                    view.update(cx, |v, cx| {
                        v.scan.settings_tab = super::SettingsTab::Document;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();

                let rot_label = cx
                    .debug_bounds("scan-doc-rotation-label")
                    .expect("doc rotation label drawn");
                let rot_ctrl = cx
                    .debug_bounds("scan-doc-rotation-control")
                    .expect("doc rotation control drawn");
                let margins_label = cx
                    .debug_bounds("scan-doc-margins-label")
                    .expect("doc margins label drawn");
                // A content-sized label may be shorter than the former 56 px
                // allowance. Every word must fit at its actual weight and scale.
                let needed = |cx: &mut gpui::VisualTestContext,
                              key: &'static str,
                              size: f32,
                              weight: FontWeight| {
                    cx.update(|window, _| {
                        strings
                            .text(key)
                            .split_whitespace()
                            .map(|word| {
                                let mut run = window.text_style().to_run(word.len());
                                run.font.weight = weight;
                                window
                                    .text_system()
                                    .shape_line(
                                        word.to_owned().into(),
                                        px(size * scale),
                                        &[run],
                                        None,
                                    )
                                    .width
                            })
                            .fold(px(0.), Pixels::max)
                    })
                };
                let rotation = needed(
                    cx,
                    "scanCleanup.settings.rotation",
                    tokens::TEXT_SIZE_SECONDARY,
                    FontWeight::MEDIUM,
                );
                let margins = needed(
                    cx,
                    "scanCleanup.margins.title",
                    tokens::TEXT_SIZE_BODY_SM,
                    FontWeight::SEMIBOLD,
                );
                assert!(
                    rot_label.size.width + px(0.5) >= rotation,
                    "{locale} Rotation needs {rotation:?} at {scale}: {rot_label:?}"
                );
                assert!(
                    margins_label.size.width + px(0.5) >= margins,
                    "{locale} Margins needs {margins:?} at {scale}: {margins_label:?}"
                );
                if scale >= 1.25 {
                    assert!(
                        rot_label.bottom() <= rot_ctrl.top() + px(1.0),
                        "Rotation row must stack at scale {scale} in default 320 px panel: label={rot_label:?} ctrl={rot_ctrl:?}"
                    );
                }

                // Switch to This Page tab and check its Rotation row too.
                cx.update(|window, cx| {
                    view.update(cx, |v, cx| {
                        v.scan.settings_tab = super::SettingsTab::Page;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
                let page_rot_label = cx
                    .debug_bounds("scan-page-rotation-label")
                    .expect("page rotation label drawn");
                let page_rot_ctrl = cx
                    .debug_bounds("scan-page-rotation-control")
                    .expect("page rotation control drawn");
                assert!(
                    page_rot_label.size.width + px(0.5) >= rotation,
                    "{locale} Page Rotation needs {rotation:?} at scale {scale}: {page_rot_label:?}"
                );
                if scale >= 1.25 {
                    assert!(
                        page_rot_label.bottom() <= page_rot_ctrl.top() + px(1.0),
                        "Page Rotation row must stack at scale {scale} in default 320 px panel: label={page_rot_label:?} ctrl={page_rot_ctrl:?}"
                    );
                }
            }
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn widening_scan_settings_leaves_the_controls_together(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-control-width", cx);
        cx.simulate_resize(gpui::size(px(2200.), px(960.)));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.settings_width = 1200.;
                v.scan.advanced_open = true;
                v.scan_edit(|o| o.margins_mm = Margins::all(20.), cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let panel = cx.debug_bounds("scan-settings").unwrap();
        assert!(panel.size.width >= px(1000.));
        cx.read(|cx| {
            let ui = view.read(cx).scan.controls_ui.as_ref().unwrap();
            for bounds in [
                ui.doc_output.read(cx).trigger_bounds(),
                ui.doc_layout.read(cx).trigger_bounds(),
            ] {
                assert!(bounds.size.width > px(0.) && bounds.right() <= panel.left() + px(420.));
            }
        });
        for id in [
            "scan-settings-tabs-1",
            "scan-doc-rotation-control",
            "scan-doc-margin-all-input-area",
            "scan-doc-reset-btn",
        ] {
            let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
            assert!(
                bounds.right() <= panel.left() + px(420.),
                "{id}: {bounds:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn narrow_scan_settings_keep_their_trailing_controls_at_double_scale(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::catalog::{Strings, language};
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-narrow-fields", cx);
        // Give every target a real hit area without scrolling the body between clicks.
        cx.simulate_resize(gpui::size(px(1600.), px(5200.)));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan_edit(
                    |o| {
                        o.layout_mode = LayoutMode::ForceTwoPage;
                        o.margins_mm = Margins::all(20.);
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        for locale in ["de", "ru"] {
            for width in [240., 260.] {
                cx.update(|window, cx| {
                    let active = &mut cx.global_mut::<Settings>().active;
                    active.set_scale_override_for_test(Some(2.));
                    active.strings = Strings::new(language(locale));
                    view.update(cx, |v, cx| {
                        v.scan.settings_width = width;
                        v.scan.margins_linked = false;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
                let panel = cx.debug_bounds("scan-settings").unwrap();
                assert_eq!(panel.size.width, px(width));
                let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
                    let b = cx
                        .debug_bounds(id)
                        .unwrap_or_else(|| panic!("{locale} {width} {id}"));
                    assert!(
                        b.left() >= panel.left() && b.right() <= panel.right(),
                        "{locale} {width} {id}: {b:?} in {panel:?}"
                    );
                    cx.simulate_click(b.center(), Modifiers::none());
                    cx.run_until_parked();
                };
                click(cx, "scan-settings-tabs-1");
                assert_eq!(
                    cx.read(|cx| view.read(cx).scan.settings_tab),
                    SettingsTab::Page
                );
                cx.simulate_keystrokes("left");
                cx.run_until_parked();
                assert_eq!(
                    cx.read(|cx| view.read(cx).scan.settings_tab),
                    SettingsTab::Document
                );
                click(cx, "scan-settings-tabs-0");
                click(cx, "scan-doc-reading-order-2");
                assert_eq!(
                    cx.read(|cx| view.read(cx).scan_options(cx).reading_order),
                    ReadingOrder::Rtl
                );
                cx.simulate_keystrokes("left");
                cx.run_until_parked();
                assert_eq!(
                    cx.read(|cx| view.read(cx).scan_options(cx).reading_order),
                    ReadingOrder::Ltr
                );
                click(cx, "scan-doc-reading-order-0");
                for (side, id) in [
                    (Side::Top, "scan-doc-margin-top-increment"),
                    (Side::Bottom, "scan-doc-margin-bottom-increment"),
                    (Side::Left, "scan-doc-margin-left-increment"),
                    (Side::Right, "scan-doc-margin-right-increment"),
                ] {
                    let value =
                        |cx: &App| margin_side(view.read(cx).scan_options(cx).margins_mm, side);
                    let before = cx.read(value);
                    click(cx, id);
                    assert_eq!(cx.read(value), before + 1.);
                    cx.simulate_keystrokes("down enter");
                    cx.run_until_parked();
                    assert_eq!(cx.read(value), before);
                }
                click(cx, "scan-doc-reset-btn");
                assert!(cx.debug_bounds("scan-doc-reset-changes").is_some());
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(cx.debug_bounds("scan-doc-reset-changes").is_none());
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// At twice the size the default panel still shows every margin and both tab names.
    #[gpui::test]
    fn margins_and_tab_names_stay_whole_at_200_percent(cx: &mut gpui::TestAppContext) {
        use crate::shell::catalog::{Strings, language};
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-panel-scale-200", cx);
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.settings_width = super::super::SETTINGS_WIDTH_DEFAULT;
                v.scan_edit(|o| o.margins_mm = Margins::all(20.0), cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let scale = 2.0;
        let mut faults = Vec::new();
        for locale in ["en", "de", "ru", "pt"] {
            let strings = Strings::new(language(locale));
            let page = fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", "140".to_owned())],
            );
            let names = [
                strings
                    .text("scanCleanup.settings.tabs.document")
                    .to_owned(),
                page,
            ];
            for (tab, linked) in [
                (SettingsTab::Document, true),
                (SettingsTab::Document, false),
                (SettingsTab::Page, true),
                (SettingsTab::Page, false),
            ] {
                cx.update(|window, cx| {
                    let active = &mut cx.global_mut::<Settings>().active;
                    active.set_scale_override_for_test(Some(scale));
                    active.strings = strings.clone();
                    view.update(cx, |v, cx| {
                        v.scan.settings_tab = tab;
                        v.scan.margins_linked = linked;
                        cx.notify();
                    });
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
                let width = |cx: &mut gpui::VisualTestContext, text: &str| {
                    cx.update(|window, _| {
                        let run = window.text_style().to_run(text.len());
                        let size = px(tokens::TEXT_SIZE_BODY_SM * scale);
                        let text = text.to_owned().into();
                        let line = window.text_system().shape_line(text, size, &[run], None);
                        line.width
                    })
                };
                let number = width(cx, "20");
                let fields: &[&'static str] = match (tab, linked) {
                    (SettingsTab::Document, true) => &["scan-doc-margin-all-input-area"],
                    (SettingsTab::Page, true) => &["scan-page-margin-all-input-area"],
                    (SettingsTab::Document, false) => &[
                        "scan-doc-margin-top-input-area",
                        "scan-doc-margin-right-input-area",
                    ],
                    (SettingsTab::Page, false) => &[
                        "scan-page-margin-top-input-area",
                        "scan-page-margin-right-input-area",
                    ],
                };
                for field in fields {
                    let room = cx.debug_bounds(field).unwrap().size.width;
                    if room < number {
                        faults.push(format!("{locale} {field}: {room:?} for {number:?}"));
                    }
                }
                for (tab, name) in ["scan-settings-tabs-0-label", "scan-settings-tabs-1-label"]
                    .into_iter()
                    .zip(&names)
                {
                    let room = cx.debug_bounds(tab).unwrap().size.width;
                    for word in name.split_whitespace() {
                        let needed = width(cx, word);
                        if room + px(1.) < needed {
                            faults.push(format!("{locale} {word}: {room:?} for {needed:?}"));
                        }
                    }
                }
            }
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
        assert!(faults.is_empty(), "{}", faults.join("\n"));
    }

    /// A page that follows the document shows "Same as all pages" cleanly when closed
    /// and never cuts the inherited mode description in the open menu across long languages.
    #[gpui::test]
    fn the_output_a_page_takes_from_the_document_is_never_cut(cx: &mut gpui::TestAppContext) {
        use crate::shell::catalog::{Strings, language};
        struct Panel(Entity<Select<Option<OutputMode>>>);
        impl Render for Panel {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .debug_selector(|| "panel".into())
                    .w(px(230.))
                    .child(select(&self.0, "output", "Output", cx).whole_label())
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let output = cx.update(|cx| Select::new(Vec::new(), Some(None), cx));
        let shown = output.clone();
        let window = cx.open_window(gpui::size(px(500.), px(460.)), move |_, _| Panel(shown));
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let mut cut = Vec::new();
        for locale in ["en", "de", "ru", "fr"] {
            let strings = Strings::new(language(locale));
            for scale in [1.0_f32, 2.0] {
                for &mode in &OutputMode::ALL[1..] {
                    let options = page_output_options(Some(mode), &strings);
                    assert_eq!(
                        options[0].label.as_ref(),
                        strings.text("scanCleanup.pages.sameAsAllPages")
                    );
                    assert!(
                        options[0]
                            .description
                            .as_deref()
                            .is_some_and(|d| d.contains(strings.text(output_key(mode)))),
                        "{locale}: missing inherited output description on option 0"
                    );
                    cx.update(|window, cx| {
                        cx.global_mut::<Settings>()
                            .active
                            .set_scale_override_for_test(Some(scale));
                        output.update(cx, |output, cx| {
                            output.set_options(options, cx);
                            output.open(window, cx);
                        });
                        window.refresh();
                        window.draw(cx).clear(cx);
                    });
                    let panel = cx.debug_bounds("panel").unwrap();
                    let list = cx.debug_bounds("select-listbox").unwrap();
                    let check = cx.debug_bounds("output-option-0-check").unwrap();
                    // Check mark sits on the left side of the open option row.
                    if check.left() >= list.center().x {
                        cut.push(format!(
                            "{locale} x{scale}: check {check:?} not on left of {list:?}"
                        ));
                    }
                    if list.right() > px(500.) || list.left() < px(0.) {
                        cut.push(format!("{locale} x{scale}: listbox {list:?} overflows"));
                    }
                    let trigger = output.read_with(&cx, |s, _| s.trigger_bounds());
                    if trigger.right() > panel.right() + px(1.) {
                        cut.push(format!(
                            "{locale} x{scale}: trigger {trigger:?} exceeds {panel:?}"
                        ));
                    }
                    cx.update(|window, cx| {
                        output.update(cx, |output, cx| output.close(false, window, cx));
                    });
                }
            }
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        assert!(cut.is_empty(), "{}", cut.join("\n"));
    }
    #[test]
    fn scan_and_ocr_plain_words_and_binarization_descriptions_cover_every_language() {
        for (language, &(code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(language);

            // Every binarization method has a localized plain label and a distinct description.
            let mut descriptions = std::collections::HashSet::new();
            for &method in Binarization::ALL {
                let label_key = binarization_key(method);
                let label = strings.text(label_key);
                assert_ne!(label, label_key, "{code}: missing {label_key}");
                if method != Binarization::Auto {
                    let bare_surnames = ["otsu", "sauvola", "wolf", "оцу", "саувола", "вольф"];
                    assert!(
                        !bare_surnames.contains(&label.trim().to_lowercase().as_str()),
                        "{code}: {label_key} must explain the method, got bare {label:?}"
                    );
                }

                let desc_key = binarization_description_key(method);
                let desc = strings.text(desc_key);
                assert_ne!(desc, desc_key, "{code}: missing {desc_key}");
                assert!(!desc.trim().is_empty(), "{code}: empty {desc_key}");
                assert!(
                    descriptions.insert(desc.to_owned()),
                    "{code}: duplicate binarization description {desc:?}"
                );
            }

            // Binarization / Preprocessing / Offcut jargon must not appear in primary labels.
            let bin_label = strings.text("scanCleanup.advanced.binarization.label");
            assert!(
                !bin_label.to_lowercase().contains("binari")
                    && !bin_label.to_lowercase().contains("бинариз"),
                "{code}: binarization label still uses jargon: {bin_label:?}"
            );
            let ocr_cleanup = strings.text("ocr.preprocessing.label");
            for jargon in [
                "preprocessing",
                "предобработ",
                "prétraitement",
                "vorverarbeitung",
                "preprocesamiento",
                "pre-elaborazione",
                "pré-processamento",
                "voorbewerking",
            ] {
                assert!(
                    !ocr_cleanup.to_lowercase().contains(jargon),
                    "{code}: ocr.preprocessing.label still uses jargon: {ocr_cleanup:?}"
                );
            }

            let offcut = strings.text("scanCleanup.pages.classification.offcut");
            for bad in ["offcut", "recorte", "ritaglio", "chute", "обрезок"] {
                assert_ne!(
                    offcut.trim().to_lowercase(),
                    bad,
                    "{code}: offcut label must not be {offcut:?}"
                );
            }
            for count in [1usize, 2, 5] {
                let summary = strings.count("scanCleanup.summaryDetails.offcuts", count);
                assert!(
                    !summary.to_lowercase().contains("offcut")
                        && !summary.contains('{')
                        && !summary.contains("scanCleanup."),
                    "{code}: offcut summary({count}) invalid: {summary:?}"
                );
            }

            let split_abstained = strings
                .text("scanCleanup.pages.diagnostics.splitAbstained")
                .to_lowercase();
            for jargon in [
                "detector",
                "detetor",
                "détecteur",
                "rilevatore",
                "teilungserkennung",
                "алгоритм",
                "abstain",
            ] {
                assert!(
                    !split_abstained.contains(jargon),
                    "{code}: splitAbstained still uses jargon: {split_abstained:?}"
                );
            }

            let reconciled = strings
                .text("scanCleanup.pages.diagnostics.reconciled")
                .to_lowercase();
            for jargon in [
                "reconcil",
                "hinweise",
                "indices",
                "indícios",
                "informatie",
                "данным",
            ] {
                assert!(
                    !reconciled.contains(jargon),
                    "{code}: reconciled still uses technical phrasing: {reconciled:?}"
                );
            }

            let otsu_label = strings
                .text("scanCleanup.advanced.binarization.otsu")
                .to_lowercase();
            for misleading in [
                "even lighting",
                "gleichmäßiges licht",
                "luz uniforme",
                "éclairage uniforme",
                "luce uniforme",
                "gelijkmatig licht",
                "ровный свет",
            ] {
                assert!(
                    !otsu_label.contains(misleading),
                    "{code}: otsu label misstates local/Auto behavior: {otsu_label:?}"
                );
            }

            let otsu_desc = strings
                .text("scanCleanup.advanced.binarization.description.otsu")
                .to_lowercase();
            for misleading in [
                "one balance",
                "einen wert",
                "único punto",
                "seul équilibre",
                "unico equilibrio",
                "één balans",
                "único equilíbrio",
                "один баланс",
            ] {
                assert!(
                    !otsu_desc.contains(misleading),
                    "{code}: otsu description falsely claims one page-wide threshold: {otsu_desc:?}"
                );
            }

            let sauvola_desc = strings
                .text("scanCleanup.advanced.binarization.description.sauvola")
                .to_lowercase();
            for misleading in [
                "each word",
                "jedes wort",
                "cada palabra",
                "chaque mot",
                "ogni parola",
                "elk woord",
                "cada palavra",
                "каждого слова",
            ] {
                assert!(
                    !sauvola_desc.contains(misleading),
                    "{code}: sauvola description falsely claims word boundaries: {sauvola_desc:?}"
                );
            }

            let wolf_desc = strings
                .text("scanCleanup.advanced.binarization.description.wolf")
                .to_lowercase();
            for misleading in [
                "darkest ink",
                "dunkelsten tinte",
                "tinta más oscura",
                "encre la plus foncée",
                "inchiostro più scuro",
                "donkerste inkt",
                "tinta mais escura",
                "тёмным буквам",
            ] {
                assert!(
                    !wolf_desc.contains(misleading),
                    "{code}: wolf description falsely claims literal darkest ink: {wolf_desc:?}"
                );
            }

            let dpi_limited = strings.text("ocr.diagnostic.sourceDpiLimited");
            assert!(
                dpi_limited.contains("{page}"),
                "{code}: sourceDpiLimited missing {{page}} placeholder: {dpi_limited:?}"
            );
            let dpi_limited_lower = dpi_limited.to_lowercase();
            for scan_only in [
                "low scan",
                "scanauflösung",
                "del escaneo",
                "du scan",
                "della scansione",
                "scanresolutie",
                "da digitalização",
                "разрешение скана",
            ] {
                assert!(
                    !dpi_limited_lower.contains(scan_only),
                    "{code}: sourceDpiLimited falsely blames low scan resolution alone: {dpi_limited:?}"
                );
            }

            for dewarp_key in [
                "scanCleanup.settings.inkNeedsContentBoxes",
                "scanCleanup.pages.diagnostics.dewarp",
            ] {
                let text = strings.text(dewarp_key).to_lowercase();
                for auto_word in [
                    "automatic",
                    "automatisch",
                    "automátic",
                    "automatique",
                    "automatica",
                    "автоматическ",
                ] {
                    assert!(
                        !text.contains(auto_word),
                        "{code}: {dewarp_key} should align without {auto_word:?}: {text:?}"
                    );
                }
            }

            if code != "en" {
                let detect_hint = strings.text("scanCleanup.activity.stepHint.detect");
                assert!(
                    !detect_hint.to_lowercase().contains("spreads"),
                    "{code}: detect step hint leaked English 'spreads': {detect_hint:?}"
                );
            }
        }
    }

    #[gpui::test]
    fn binarization_note_renders_in_advanced_and_updates_for_each_method(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-binarization-note", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.settings_tab = super::SettingsTab::Document;
                v.scan.settings_width = super::super::SETTINGS_WIDTH_MIN;
                v.scan.advanced_open = false;
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("scan-doc-binarization-note").is_none(),
            "binarization note should stay hidden while Advanced is collapsed"
        );

        let scale = 1.5_f32;
        cx.update(|window, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(Some(scale));
            view.update(cx, |v, cx| {
                v.scan.advanced_open = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let mut observed_descriptions = std::collections::HashSet::new();
        let mut trigger_heights = Vec::new();
        for &method in Binarization::ALL {
            let (expected_label, expected_value, expected_desc) = cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.scan_edit(|o| o.binarization = method, cx);
                });
                window.draw(cx).clear(cx);
                let strings = cx.global::<Settings>().active.strings.clone();
                let label = strings
                    .text("scanCleanup.advanced.binarization.label")
                    .to_owned();
                let value = strings.text(binarization_key(method)).to_owned();
                let desc = strings
                    .text(binarization_description_key(method))
                    .to_owned();

                let nodes = crate::ui::a11y_nodes(window);
                let combo = nodes
                    .values()
                    .find(|n| {
                        n["aria"]["role"] == "ComboBox"
                            && n["aria"]["label"].as_str() == Some(&label)
                    })
                    .unwrap_or_else(|| {
                        panic!("binarization ComboBox missing in a11y tree for {method:?}")
                    });
                assert_eq!(
                    combo["aria"]["value"].as_str(),
                    Some(value.as_str()),
                    "ComboBox value did not update for {method:?}"
                );
                assert_eq!(
                    combo["aria"]["description"].as_str(),
                    Some(desc.as_str()),
                    "ComboBox aria_description did not update for {method:?}"
                );
                let height = view
                    .read(cx)
                    .scan
                    .controls_ui
                    .as_ref()
                    .expect("scan controls_ui")
                    .doc_binarization
                    .read(cx)
                    .trigger_bounds()
                    .size
                    .height;
                trigger_heights.push(height);
                (label, value, desc)
            });
            cx.run_until_parked();

            let bounds = cx
                .debug_bounds("scan-doc-binarization-note")
                .unwrap_or_else(|| panic!("binarization note not drawn for {method:?}"));
            assert!(
                bounds.size.width > px(80.0) && bounds.size.height > px(10.0),
                "binarization note for {method:?} collapsed: {bounds:?}"
            );
            assert!(!expected_label.is_empty() && !expected_value.is_empty());
            observed_descriptions.insert(expected_desc);
        }

        assert_eq!(
            observed_descriptions.len(),
            Binarization::ALL.len(),
            "every binarization method must render a distinct live description"
        );
        let single_line_h = px(tokens::CONTROL_HEIGHT_SM * scale);
        assert!(
            trigger_heights[0] > single_line_h + px(4.0),
            "narrow 240 px binarization trigger at 150% scale must wrap instead of truncating: got {:?}, single-line {single_line_h:?}",
            trigger_heights[0]
        );
        for h in &trigger_heights[1..] {
            assert_eq!(
                *h, trigger_heights[0],
                "wrapped binarization trigger height must stay steady across options: {trigger_heights:?}"
            );
        }

        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod reset_tests {
    use crate::{
        application::grant::Grant,
        scan::preferences,
        viewport::tab::tests::{install, test_tab},
        workspace::document::SharedDocument,
    };
    use gpui::prelude::*;

    #[gpui::test]
    fn stable_auto_book_does_not_label_scan_one_changed(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        std::fs::write(&path, crate::whiteboard::build_blank_pdf(4)).unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let hash = crate::preview_cache::hash_file(&path).unwrap();
        install(cx, Some(dir.path().to_owned()), None);
        cx.update(crate::field::install);
        for schema in [1, 2] {
            let stored = serde_json::json!({
                "schemaVersion":schema, "settings":{},
                "documentOverrides": {hash.clone(): {
                    "lastUsedAtMs": preferences::now_ms() - 6. * 86_400_000.,
                    "overrides":{"1":{"excluded":false, "rotationDegrees":0,
                        "layoutOverride":"auto", "manualSplit":{"xNormalized":0.494,"rotationDegrees":0}}}
                }}
            });
            std::fs::write(preferences::path(dir.path()), stored.to_string()).unwrap();
            let shared = cx.update(|cx| {
                cx.new(|cx| {
                    let mut d = SharedDocument::new(path.clone(), revision.clone(), None, cx);
                    d.adopt_grant(&grant);
                    d
                })
            });
            let (view, wc) = cx
                .add_window_view(|window, cx| test_tab("auto", shared.clone(), &grant, window, cx));
            wc.update(|window, cx| view.update(cx, |v, cx| v.toggle_scan(window, cx)));
            wc.run_until_parked();
            let options = wc.read(|cx| view.read(cx).scan_options(cx));
            assert_eq!(options.layout_mode, super::LayoutMode::Auto);
            assert!(
                super::page_changed_fields(&options, &[options.page(1)], &super::Strings::new(0))
                    .is_empty()
            );
        }
    }

    #[gpui::test]
    fn unreadable_settings_are_explained_inside_scan_cleanup(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        std::fs::write(preferences::path(dir.path()), b"{").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        install(cx, Some(dir.path().to_owned()), None);
        cx.update(crate::field::install);
        let shared =
            cx.update(|cx| cx.new(|cx| SharedDocument::new(path, "rev-1".into(), None, cx)));
        for pane in ["first", "second"] {
            let (view, window_cx) =
                cx.add_window_view(|window, cx| test_tab(pane, shared.clone(), &grant, window, cx));
            window_cx.simulate_accessibility_activation();
            window_cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(1000.)));
            for opening in 0..2 {
                window_cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx))
                });
                window_cx.run_until_parked();
                window_cx.refresh().unwrap();
                let tree = window_cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
                assert_eq!(
                    tree.contains("We used the defaults"),
                    pane == "first" && opening == 0,
                    "{pane} opening {opening}"
                );
                window_cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx))
                });
            }
        }
        assert!(!preferences::path(dir.path()).exists());
    }
}
