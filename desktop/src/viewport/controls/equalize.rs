//! Make Pages the Same Size (D49, Next only).
//!
//! Buckets pages in O(N) by visible size (`1 pt` quantization) and `/VP`
//! measurement-viewport flag, then groups them into at most six result
//! categories for the chosen target:
//! - Already this size (`±1 pt`)
//! - Same shape (`±10%` aspect ratio, same orientation): `Resize` by default
//! - Slightly different shape (`10%..35%`, same orientation, margins added): `Resize` by default
//! - Different orientation: `Leave alone` by default
//! - Different shape (`>35%` aspect difference): `Leave alone` by default
//! - Has a measuring scale (`/VP`): `Leave alone` by default
//!
//! Each category row shows its page count, size or size range in the active
//! display unit (`mm` default, `in` for US English, `pt` optional), a short
//! page list, an inline `Resize` / `Leave alone` segmented control, and an
//! expandable virtualized (`uniform_list`) breakdown of individual sizes.

use super::{AfterOcr, Dialog, Panel, Targets, Viewer};
use crate::{
    jobs::Stop,
    layout::PageBox,
    pilot_edit::{EqualizeOutcome, EqualizePage, PageOp, PageProgress, Paged},
    shell::{catalog::LANGUAGES, settings::Settings, theme::Theme},
    ui::{
        self, DialogButton, Disclosure, NumberField, NumberFieldConfig, ProgressBar, SegmentOption,
        SegmentedControl, Select, SelectChanged, SelectOption, ToastItem, ToastLifetime, ToastTone,
        tokens,
    },
    viewport::unit::Unit,
};
use gpui::{
    AnyElement, App, Context, Entity, Focusable, Subscription, UniformListScrollHandle, Window,
    div, prelude::*, px, uniform_list,
};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Grouping tolerance in standard PDF points (1/72 inch).
const SIZE_TOLERANCE_PT: f64 = 1.0;
/// Aspect-ratio tolerance for "same shape" (<=3%: visually no letterbox margins; Letter vs A4 at 9.3% reports margins added).
const SAME_SHAPE_ASPECT_RATIO: f64 = 1.03;
/// Upper aspect-ratio bound for defaulting to Resize; above this defaults to Leave.
const RESIZE_MAX_ASPECT_RATIO: f64 = 1.35;
/// Portrait/landscape orientation margin (square pages fall within ±5%).
const ORIENTATION_RATIO: f64 = 1.05;
/// Maximum custom page size in points (PDF 1.7 Annex C standard ceiling).
const MAX_CUSTOM_PT: f64 = 14_400.0;
/// Standard A4 portrait dimensions in points.
const A4_PORTRAIT: (f64, f64) = (595.28, 841.89);
/// Standard US Letter portrait dimensions in points.
const LETTER_PORTRAIT: (f64, f64) = (612.0, 792.0);

static NOTICE_SEQ: AtomicU64 = AtomicU64::new(1);
static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
pub(super) struct EqualizeNotice {
    seq: u64,
    outcome: EqualizeOutcome,
}

fn default_unit(locale: &str) -> Unit {
    if locale.eq_ignore_ascii_case("en") || locale.eq_ignore_ascii_case("en-us") {
        Unit::In
    } else {
        Unit::Mm
    }
}

fn unit_label_key(unit: Unit) -> &'static str {
    match unit {
        Unit::Mm => "equalizeSizes.unitMm",
        Unit::In => "equalizeSizes.unitIn",
        Unit::Pt => "equalizeSizes.unitPt",
    }
}

/// A positive length as the number field reads it.
pub(crate) fn parse_decimal(raw: &str) -> Option<f64> {
    ui::parse_localized_number(raw, None).filter(|value| *value > 0.0)
}

fn decimal_separator(cx: &App) -> &'static str {
    cx.global::<Settings>().active.strings.decimal_separator()
}

fn format_unit_number(value_pt: f64, unit: Unit, decimal_sep: &str) -> String {
    ui::format_localized_number(
        unit.points_to_unit(value_pt),
        unit.max_fraction_digits(),
        decimal_sep,
    )
}

/// The number a field shows for a length in points, rounded to the unit.
fn shown_number(pt: Option<f64>, unit: Unit) -> Option<f64> {
    parse_decimal(&format_unit_number(pt?, unit, "."))
}

/// A length in points a page can have.
fn admitted(pt: Option<f64>) -> Option<f64> {
    pt.filter(|pt| (1.0..=MAX_CUSTOM_PT).contains(pt))
}

pub(crate) fn format_size_in_unit(
    width_pt: f64,
    height_pt: f64,
    unit: Unit,
    unit_label: &str,
    decimal_sep: &str,
) -> String {
    format!(
        "{} × {} {unit_label}",
        format_unit_number(width_pt, unit, decimal_sep),
        format_unit_number(height_pt, unit, decimal_sep),
    )
}

pub(crate) fn format_size_range(
    min_w: f64,
    max_w: f64,
    min_h: f64,
    max_h: f64,
    unit: Unit,
    unit_label: &str,
    decimal_sep: &str,
) -> String {
    if (max_w - min_w).abs() <= SIZE_TOLERANCE_PT && (max_h - min_h).abs() <= SIZE_TOLERANCE_PT {
        format_size_in_unit(min_w, min_h, unit, unit_label, decimal_sep)
    } else {
        format!(
            "{} × {} – {} × {} {unit_label}",
            format_unit_number(min_w, unit, decimal_sep),
            format_unit_number(min_h, unit, decimal_sep),
            format_unit_number(max_w, unit, decimal_sep),
            format_unit_number(max_h, unit, decimal_sep),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orientation {
    Portrait,
    Landscape,
    Square,
}

impl Orientation {
    fn of(width: f64, height: f64) -> Self {
        if height > width * ORIENTATION_RATIO {
            Self::Portrait
        } else if width > height * ORIENTATION_RATIO {
            Self::Landscape
        } else {
            Self::Square
        }
    }

    fn opposite(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Portrait, Self::Landscape) | (Self::Landscape, Self::Portrait)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GroupKind {
    MatchesTarget,
    SameShape,
    SlightlyDifferent,
    DifferentOrientation,
    DifferentShape,
    MeasurementViewport,
}

impl GroupKind {
    const ALL: [GroupKind; 6] = [
        Self::MatchesTarget,
        Self::SameShape,
        Self::SlightlyDifferent,
        Self::DifferentOrientation,
        Self::DifferentShape,
        Self::MeasurementViewport,
    ];

    fn default_action(self) -> GroupAction {
        match self {
            Self::SameShape | Self::SlightlyDifferent => GroupAction::Resize,
            Self::MatchesTarget
            | Self::DifferentOrientation
            | Self::DifferentShape
            | Self::MeasurementViewport => GroupAction::Leave,
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::MatchesTarget => "equalizeSizes.categoryMatchesTarget",
            Self::SameShape => "equalizeSizes.categorySameShape",
            Self::SlightlyDifferent => "equalizeSizes.categorySlightlyDifferent",
            Self::DifferentOrientation => "equalizeSizes.categoryDifferentOrientation",
            Self::DifferentShape => "equalizeSizes.categoryDifferentShape",
            Self::MeasurementViewport => "equalizeSizes.categoryViewport",
        }
    }

    fn is_actionable(self) -> bool {
        self != Self::MatchesTarget
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupAction {
    Resize,
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetChoice {
    MostCommon,
    A4,
    Letter,
    Custom,
}

/// One distinct 1-pt quantized page size bucket (plus `/VP` viewport flag).
#[derive(Clone, Debug)]
pub(crate) struct SizeBucket {
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) has_viewport: bool,
    /// Zero-based page indices belonging to this bucket, in ascending order.
    pub(crate) pages: Vec<u32>,
}

/// One of at most six top-level result categories shown in the dialog.
pub(crate) struct CategoryGroup {
    pub(crate) kind: GroupKind,
    pub(crate) action: GroupAction,
    /// Indices into `EqualizeDialog::buckets` (already sorted by count desc, first page asc).
    pub(crate) bucket_indices: Vec<usize>,
    pub(crate) page_count: usize,
    pub(crate) min_w: f64,
    pub(crate) max_w: f64,
    pub(crate) min_h: f64,
    pub(crate) max_h: f64,
    pub(crate) sample_pages: String,
    pub(crate) expanded: bool,
    pub(crate) scroll: UniformListScrollHandle,
}

enum State {
    Choosing,
    Running {
        run_id: u64,
        stop: Stop,
        completed: u32,
        total: u32,
    },
}

struct EqualizeRun {
    owner: gpui::EntityId,
    run_id: u64,
    total: u32,
    doc_page_count: u32,
    focus_after: Option<gpui::FocusHandle>,
    window_handle: gpui::AnyWindowHandle,
}

pub(in crate::viewport) struct EqualizeDialog {
    targets: Targets,
    total_pages: usize,
    /// Distinct 1-pt quantized buckets sorted by `(count desc, first_page asc)`.
    buckets: Vec<SizeBucket>,
    /// At most 6 non-empty result categories for the active target.
    categories: Vec<CategoryGroup>,
    /// True when every page in the document already shares one size within `±1 pt`.
    all_equal: bool,
    /// Most common physical size across all pages (preferring non-`/VP` pages).
    most_common: (f64, f64),
    target: TargetChoice,
    target_select: Entity<Select<TargetChoice>>,
    target_locale_marker: String,
    unit: Unit,
    dimensions: [Entity<NumberField>; 2],
    /// Custom width and height in points, `None` while the field holds no number.
    custom_pt: [Option<f64>; 2],
    /// What the two fields show for them, rounded: only another number is an edit.
    shown: [Option<f64>; 2],
    state: State,
    /// Localized catalog key for the last failure, if any.
    error_key: Option<&'static str>,
    _subscriptions: Vec<Subscription>,
}

/// Visible page size in standard 1/72-inch points (after `/Rotate` and `/UserUnit`).
pub(crate) fn visible_size(page: &PageBox) -> (f64, f64) {
    let [x0, y0, x1, y1] = page.view_box;
    let u = if page.user_unit.is_finite() && page.user_unit > 0.0 {
        page.user_unit
    } else {
        1.0
    };
    let (w, h) = ((x1 - x0).abs() * u, (y1 - y0).abs() * u);
    if !page.rotation.is_multiple_of(180) {
        (h, w)
    } else {
        (w, h)
    }
}

/// Classifies a page/bucket against a target visible size `(target_w, target_h)`.
pub(crate) fn classify_group(
    width: f64,
    height: f64,
    has_viewport: bool,
    target_w: f64,
    target_h: f64,
) -> (GroupKind, GroupAction) {
    if (width - target_w).abs() <= SIZE_TOLERANCE_PT
        && (height - target_h).abs() <= SIZE_TOLERANCE_PT
    {
        return (GroupKind::MatchesTarget, GroupAction::Leave);
    }
    if has_viewport {
        return (GroupKind::MeasurementViewport, GroupAction::Leave);
    }
    let group_o = Orientation::of(width, height);
    let target_o = Orientation::of(target_w, target_h);
    if group_o.opposite(target_o) {
        return (GroupKind::DifferentOrientation, GroupAction::Leave);
    }
    if width <= 0.0 || height <= 0.0 || target_w <= 0.0 || target_h <= 0.0 {
        return (GroupKind::DifferentShape, GroupAction::Leave);
    }
    let g_aspect = height / width;
    let t_aspect = target_h / target_w;
    let aspect_ratio = (g_aspect / t_aspect).max(t_aspect / g_aspect);
    if aspect_ratio <= SAME_SHAPE_ASPECT_RATIO {
        (GroupKind::SameShape, GroupAction::Resize)
    } else if aspect_ratio <= RESIZE_MAX_ASPECT_RATIO {
        (GroupKind::SlightlyDifferent, GroupAction::Resize)
    } else {
        (GroupKind::DifferentShape, GroupAction::Leave)
    }
}

/// O(N) hash bucketing + O(B log B) sort of page sizes.
/// Returns `(buckets, most_common, all_equal)`.
pub(crate) fn bucket_pages(
    sizes: &[(f64, f64)],
    viewport_pages: &[u32],
) -> (Vec<SizeBucket>, (f64, f64), bool) {
    if sizes.is_empty() {
        return (Vec::new(), A4_PORTRAIT, true);
    }
    let vp_set: HashSet<u32> = viewport_pages.iter().copied().collect();

    struct BucketAccum {
        width: f64,
        height: f64,
        has_viewport: bool,
        pages: Vec<u32>,
    }

    let mut map: HashMap<(i64, i64, bool), BucketAccum> = HashMap::new();
    let mut has_non_vp = false;

    for (idx, &(w, h)) in sizes.iter().enumerate() {
        let page_index = idx as u32;
        let has_vp = vp_set.contains(&page_index);
        if !has_vp {
            has_non_vp = true;
        }
        let qw = w.round() as i64;
        let qh = h.round() as i64;

        map.entry((qw, qh, has_vp))
            .or_insert_with(|| BucketAccum {
                width: w,
                height: h,
                has_viewport: has_vp,
                pages: Vec::with_capacity(1),
            })
            .pages
            .push(page_index);
    }

    let most_common = map
        .iter()
        .filter(|&(&(_, _, has_vp), _)| !has_non_vp || !has_vp)
        .map(|(&(kw, kh, _), acc)| {
            let mut neighborhood = acc.pages.len();
            for w in kw.saturating_sub(1)..=kw.saturating_add(1) {
                for h in kh.saturating_sub(1)..=kh.saturating_add(1) {
                    if (w, h) == (kw, kh) {
                        continue;
                    }
                    if let Some(other) = map.get(&(w, h, !has_non_vp))
                        && (other.width - acc.width).abs() <= SIZE_TOLERANCE_PT
                        && (other.height - acc.height).abs() <= SIZE_TOLERANCE_PT
                    {
                        neighborhood += other.pages.len();
                    }
                }
            }
            let first = acc.pages.first().copied().unwrap_or(u32::MAX);
            (
                neighborhood,
                acc.pages.len(),
                std::cmp::Reverse(first),
                acc.width,
                acc.height,
            )
        })
        .max_by_key(|&(neighborhood, count, first, _, _)| (neighborhood, count, first))
        .map(|(_, _, _, w, h)| (w, h))
        .unwrap_or(A4_PORTRAIT);

    let mut buckets: Vec<SizeBucket> = map
        .into_values()
        .map(|acc| SizeBucket {
            width: acc.width,
            height: acc.height,
            has_viewport: acc.has_viewport,
            pages: acc.pages,
        })
        .collect();
    buckets.sort_by(|a, b| {
        b.pages
            .len()
            .cmp(&a.pages.len())
            .then_with(|| a.pages.first().cmp(&b.pages.first()))
    });

    let all_equal = buckets.iter().all(|b| {
        (b.width - most_common.0).abs() <= SIZE_TOLERANCE_PT
            && (b.height - most_common.1).abs() <= SIZE_TOLERANCE_PT
    });

    (buckets, most_common, all_equal)
}

/// Groups pre-sorted `buckets` into at most 6 result categories for `(target_w, target_h)` in O(B).
pub(crate) fn build_categories(
    buckets: &[SizeBucket],
    target_w: f64,
    target_h: f64,
) -> Vec<CategoryGroup> {
    struct CatAccum {
        kind: GroupKind,
        bucket_indices: Vec<usize>,
        page_count: usize,
        min_w: f64,
        max_w: f64,
        min_h: f64,
        max_h: f64,
    }

    let mut accums: [CatAccum; 6] = GroupKind::ALL.map(|kind| CatAccum {
        kind,
        bucket_indices: Vec::new(),
        page_count: 0,
        min_w: f64::INFINITY,
        max_w: 0.0,
        min_h: f64::INFINITY,
        max_h: 0.0,
    });

    for (idx, bucket) in buckets.iter().enumerate() {
        let (kind, _) = classify_group(
            bucket.width,
            bucket.height,
            bucket.has_viewport,
            target_w,
            target_h,
        );
        let slot = match kind {
            GroupKind::MatchesTarget => 0,
            GroupKind::SameShape => 1,
            GroupKind::SlightlyDifferent => 2,
            GroupKind::DifferentOrientation => 3,
            GroupKind::DifferentShape => 4,
            GroupKind::MeasurementViewport => 5,
        };
        let acc = &mut accums[slot];
        acc.bucket_indices.push(idx);
        acc.page_count += bucket.pages.len();
        acc.min_w = acc.min_w.min(bucket.width);
        acc.max_w = acc.max_w.max(bucket.width);
        acc.min_h = acc.min_h.min(bucket.height);
        acc.max_h = acc.max_h.max(bucket.height);
    }

    let mut result = Vec::with_capacity(6);
    for acc in accums {
        if acc.page_count == 0 {
            continue;
        }
        let sample_pages = sample_pages_for_category(buckets, &acc.bucket_indices, 5);
        result.push(CategoryGroup {
            kind: acc.kind,
            action: acc.kind.default_action(),
            bucket_indices: acc.bucket_indices,
            page_count: acc.page_count,
            min_w: acc.min_w,
            max_w: acc.max_w,
            min_h: acc.min_h,
            max_h: acc.max_h,
            sample_pages,
            expanded: false,
            scroll: UniformListScrollHandle::new(),
        });
    }
    result
}

/// Builds a compact sample page list for a category in O(B) without copying all page indices.
fn sample_pages_for_category(
    buckets: &[SizeBucket],
    bucket_indices: &[usize],
    max_runs: usize,
) -> String {
    if bucket_indices.len() == 1 {
        return format_page_list(&buckets[bucket_indices[0]].pages, max_runs);
    }
    // Collect earliest pages across buckets (capped so even 21,601 buckets stay O(B) fast).
    let mut earliest: Vec<u32> = Vec::with_capacity(64);
    let mut truncated = false;
    // Pick up to the 32 buckets with the smallest first page.
    let mut by_first: Vec<(u32, usize)> = bucket_indices
        .iter()
        .filter_map(|&bi| buckets[bi].pages.first().map(|&p| (p, bi)))
        .collect();
    if by_first.len() > 32 {
        by_first.select_nth_unstable_by_key(32, |&(p, _)| p);
        by_first.truncate(32);
        truncated = true;
    }
    by_first.sort_unstable_by_key(|&(p, _)| p);
    for (_, bi) in by_first {
        for &p in &buckets[bi].pages {
            earliest.push(p);
            if earliest.len() >= 64 {
                truncated = true;
                break;
            }
        }
        if earliest.len() >= 64 {
            break;
        }
    }
    earliest.sort_unstable();
    let mut formatted = format_page_list(&earliest, max_runs);
    if truncated && !formatted.ends_with('…') {
        formatted.push_str(", …");
    }
    formatted
}

/// Formats a compact 1-based page list like `1–3, 7, 12–15, …`.
pub(crate) fn format_page_list(pages: &[u32], max_runs: usize) -> String {
    let runs = crate::page_range::runs(pages.iter().map(|&p| p.saturating_add(1)));
    if runs.is_empty() {
        return String::new();
    }
    let truncated = runs.len() > max_runs;
    let shown = &runs[..runs.len().min(max_runs)];
    let mut out = shown
        .iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}–{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if truncated {
        out.push_str(", …");
    }
    out
}

/// Maps engine/page-op errors to a localized catalog key so the dialog never
/// displays raw English `error.message` strings.
pub(crate) fn equalize_error_key(error: &crate::engine::Error) -> &'static str {
    if error.user_reason == Some(crate::engine::UserReason::ChangeUncertain) {
        return "errors.pageOps.uncertain";
    }
    match error.code.as_str() {
        "busy" if error.message == "errors.pageOps.prepare" => "errors.pageOps.prepare",
        "busy" if error.message == "annotations.inventoryIncompleteDocumentParseFailure" => {
            "annotations.inventoryIncompleteDocumentParseFailure"
        }
        "busy" => "pageOps.operationInProgress",
        "stale" | "revision" => "errors.pageOps.changed",
        _ => "errors.pageOps.equalizeSizes",
    }
}

fn target_options(
    most_common: (f64, f64),
    unit: Unit,
    decimal_sep: &str,
    cx: &App,
) -> Vec<SelectOption<TargetChoice>> {
    let unit_label = text(cx, unit_label_key(unit));
    let mc_size = format_size_in_unit(most_common.0, most_common.1, unit, &unit_label, decimal_sep);
    let a4_size = format_size_in_unit(A4_PORTRAIT.0, A4_PORTRAIT.1, unit, &unit_label, decimal_sep);
    let letter_size = format_size_in_unit(
        LETTER_PORTRAIT.0,
        LETTER_PORTRAIT.1,
        unit,
        &unit_label,
        decimal_sep,
    );
    vec![
        SelectOption::new(
            TargetChoice::MostCommon,
            format!("{} ({mc_size})", text(cx, "equalizeSizes.targetMostCommon")),
        ),
        SelectOption::new(
            TargetChoice::A4,
            format!("{} ({a4_size})", text(cx, "equalizeSizes.targetA4")),
        ),
        SelectOption::new(
            TargetChoice::Letter,
            format!("{} ({letter_size})", text(cx, "equalizeSizes.targetLetter")),
        ),
        SelectOption::new(TargetChoice::Custom, text(cx, "equalizeSizes.targetCustom")),
    ]
}

impl EqualizeDialog {
    pub(in crate::viewport) fn new(
        targets: Targets,
        pages: &[PageBox],
        viewport_pages: &[u32],
        cx: &mut Context<Viewer>,
    ) -> Self {
        let sizes: Vec<(f64, f64)> = pages.iter().map(visible_size).collect();
        let total_pages = sizes.len();
        let (buckets, most_common, all_equal) = bucket_pages(&sizes, viewport_pages);
        let categories = build_categories(&buckets, most_common.0, most_common.1);

        let locale = LANGUAGES[cx.global::<Settings>().active.strings.language].0;
        let unit = default_unit(locale);
        let decimal_sep = decimal_separator(cx);
        let custom_pt = [Some(most_common.0), Some(most_common.1)];
        let shown = custom_pt.map(|pt| shown_number(pt, unit));
        let dimensions = [
            (shown[0], "equalizeSizes.customWidth"),
            (shown[1], "equalizeSizes.customHeight"),
        ]
        .map(|(value, key)| {
            NumberField::new(
                NumberFieldConfig::default().precision(6).allow_empty(true),
                value,
                text(cx, key),
                cx,
            )
        });

        let target_locale_marker = locale.to_owned();
        let target_select = Select::new(
            target_options(most_common, unit, decimal_sep, cx),
            Some(TargetChoice::MostCommon),
            cx,
        );

        let mut subscriptions = dimensions
            .iter()
            .enumerate()
            .map(|(side, number)| {
                let field = number.read(cx).field().clone();
                cx.observe(&field, move |viewer, field, cx| {
                    let value = parse_decimal(field.read(cx).text());
                    if let Some(dialog) = viewer.equalize_dialog()
                        && dialog.shown[side] != value
                    {
                        dialog.shown[side] = value;
                        dialog.custom_pt[side] = value.map(|v| dialog.unit.unit_to_points(v));
                        dialog.error_key = None;
                        dialog.reclassify();
                        cx.notify();
                    }
                })
            })
            .collect::<Vec<_>>();
        let target_sub = cx.subscribe(
            &target_select,
            |viewer, _, event: &SelectChanged<TargetChoice>, cx| {
                let Some(Dialog {
                    panel: Panel::Equalize(dialog),
                    ..
                }) = viewer.controls.dialog.as_mut()
                else {
                    return;
                };
                dialog.target = event.0;
                dialog.error_key = None;
                dialog.reclassify();
                cx.notify();
            },
        );

        subscriptions.push(target_sub);
        Self {
            targets,
            total_pages,
            buckets,
            categories,
            all_equal,
            most_common,
            target: TargetChoice::MostCommon,
            target_select,
            target_locale_marker,
            unit,
            dimensions,
            custom_pt,
            shown,
            state: State::Choosing,
            error_key: None,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn stop(&self) {
        if let State::Running { stop, .. } = &self.state {
            stop.stop();
        }
    }

    pub(super) fn is_running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    pub(crate) fn most_common_size(&self) -> (f64, f64) {
        self.most_common
    }

    fn refresh_target_options(&mut self, cx: &mut App) {
        let decimal_sep = decimal_separator(cx);
        let options = target_options(self.most_common, self.unit, decimal_sep, cx);
        self.target_select
            .update(cx, |select, cx| select.set_options(options, cx));
    }

    fn sync_locale(&mut self, cx: &mut App) {
        let locale = LANGUAGES[cx.global::<Settings>().active.strings.language].0;
        if self.target_locale_marker != locale {
            self.target_locale_marker = locale.to_owned();
            self.refresh_target_options(cx);
        }
    }

    fn target_size(&self) -> Option<(f64, f64)> {
        target_size_for(self.target, self.most_common, self.custom_pt)
    }

    fn reclassify(&mut self) {
        let Some((tw, th)) = self.target_size() else {
            return;
        };
        let mut categories = build_categories(&self.buckets, tw, th);
        for cat in &mut categories {
            if let Some(previous) = self.categories.iter().find(|old| old.kind == cat.kind) {
                cat.expanded = previous.expanded;
                cat.action = previous.action;
            }
        }
        self.categories = categories;
    }

    fn set_unit(&mut self, next: Unit, window: &mut Window, cx: &mut App) {
        if self.unit == next {
            return;
        }
        self.unit = next;
        self.shown = self.custom_pt.map(|pt| shown_number(pt, next));
        for (number, value) in self.dimensions.iter().zip(self.shown) {
            number.update(cx, |number, cx| number.set_value(value, Some(window), cx));
        }
        self.refresh_target_options(cx);
    }

    fn build_instructions(&self) -> Option<Vec<EqualizePage>> {
        let (target_w, target_h) = self.target_size()?;
        Some(build_instructions_from_categories(
            &self.buckets,
            &self.categories,
            target_w,
            target_h,
        ))
    }

    fn apply_page_count(&self) -> usize {
        if self.target_size().is_none() {
            return 0;
        }
        self.categories
            .iter()
            .filter(|c| c.kind.is_actionable() && c.action == GroupAction::Resize)
            .map(|c| c.page_count)
            .sum()
    }

    pub(super) fn rows(&self) -> Vec<String> {
        if self.is_running() {
            return vec!["cancel-run".into()];
        }
        let mut rows = vec!["target".into(), "unit".into()];
        if self.target == TargetChoice::Custom {
            rows.push("custom-width".into());
            rows.push("custom-height".into());
        }
        for (idx, cat) in self.categories.iter().enumerate() {
            rows.push(format!("category:{idx}:{:?}", cat.kind));
        }
        rows.push("apply".into());
        rows.push("close".into());
        rows
    }
}

pub(crate) fn target_size_for(
    target: TargetChoice,
    most_common: (f64, f64),
    custom_pt: [Option<f64>; 2],
) -> Option<(f64, f64)> {
    let landscape = Orientation::of(most_common.0, most_common.1) == Orientation::Landscape;
    match target {
        TargetChoice::MostCommon => Some(most_common),
        TargetChoice::A4 => Some(if landscape {
            (A4_PORTRAIT.1, A4_PORTRAIT.0)
        } else {
            A4_PORTRAIT
        }),
        TargetChoice::Letter => Some(if landscape {
            (LETTER_PORTRAIT.1, LETTER_PORTRAIT.0)
        } else {
            LETTER_PORTRAIT
        }),
        TargetChoice::Custom => Some((admitted(custom_pt[0])?, admitted(custom_pt[1])?)),
    }
}

pub(crate) fn build_instructions_from_categories(
    buckets: &[SizeBucket],
    categories: &[CategoryGroup],
    target_w: f64,
    target_h: f64,
) -> Vec<EqualizePage> {
    let mut instructions = Vec::new();
    for cat in categories {
        if !cat.kind.is_actionable() || cat.action != GroupAction::Resize {
            continue;
        }
        for &bi in &cat.bucket_indices {
            for &page_index in &buckets[bi].pages {
                instructions.push(EqualizePage {
                    page_index,
                    target_width: target_w,
                    target_height: target_h,
                });
            }
        }
    }
    instructions.sort_by_key(|item| item.page_index);
    instructions
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn page_count_label(count: usize, cx: &App) -> String {
    if count == 1 {
        text(cx, "equalizeSizes.pageCountOne")
    } else {
        cx.global::<Settings>()
            .active
            .strings
            .count("equalizeSizes.pageCountMany", count)
    }
}

fn page_list_label(count: usize, pages: &str, cx: &App) -> String {
    let key = if count == 1 {
        "equalizeSizes.pagePrefixOne"
    } else {
        "equalizeSizes.pagesPrefix"
    };
    text(cx, key).replace("{pages}", pages)
}

impl Viewer {
    pub(super) fn equalize_open(
        &mut self,
        targets: Targets,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pages: Vec<PageBox> = self.pages().to_vec();
        let vp: Vec<u32> = self.viewport_pages().to_vec();
        let dialog = EqualizeDialog::new(targets, &pages, &vp, cx);
        let focus_target = dialog.target_select.read(cx).focus_handle(cx);
        self.show_panel(Panel::Equalize(Box::new(dialog)), window, cx);
        window.focus(&focus_target, cx);
    }

    pub(super) fn equalize_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Equalize(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        dialog.rows()
    }

    fn equalize_dialog(&mut self) -> Option<&mut EqualizeDialog> {
        let Dialog {
            panel: Panel::Equalize(dialog),
            ..
        } = self.controls.dialog.as_mut()?
        else {
            return None;
        };
        Some(dialog)
    }

    pub(in crate::viewport) fn equalize_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &App,
    ) -> Option<ToastItem> {
        let notice = self.controls.equalize_notice?;
        let seq = notice.seq;
        let outcome = notice.outcome;
        let title = text(cx, "equalizeSizes.dialogTitle");
        let summary = text(cx, "equalizeSizes.toastSummary")
            .replace("{resized}", &outcome.resized.to_string())
            .replace("{skipped}", &outcome.skipped.to_string());
        let description = if outcome.skipped_pattern > 0 {
            let pat = text(cx, "equalizeSizes.toastPatternSkipped")
                .replace("{count}", &outcome.skipped_pattern.to_string());
            format!("{summary} ({pat})")
        } else {
            summary
        };
        let tone = if outcome.skipped_pattern > 0 {
            ToastTone::Warning
        } else if outcome.resized > 0 {
            ToastTone::Success
        } else {
            ToastTone::Info
        };
        let weak = viewer.downgrade();
        let expire_weak = viewer.downgrade();
        Some(
            ToastItem::new(format!("viewer-equalize-{tab_id}"), tone, title)
                .revision(seq)
                .description(description)
                .lifetime(ToastLifetime::Default)
                .on_dismiss(move |_, cx| {
                    let _ = weak.update(cx, |viewer, cx| {
                        if viewer
                            .controls
                            .equalize_notice
                            .is_some_and(|n| n.seq == seq)
                        {
                            viewer.controls.equalize_notice = None;
                            cx.notify();
                        }
                    });
                })
                .on_expire(move |cx| {
                    let _ = expire_weak.update(cx, |viewer, cx| {
                        if viewer
                            .controls
                            .equalize_notice
                            .is_some_and(|n| n.seq == seq)
                        {
                            viewer.controls.equalize_notice = None;
                            cx.notify();
                        }
                    });
                }),
        )
    }

    pub(super) fn record_equalize_outcome(&mut self, outcome: EqualizeOutcome) {
        self.controls.equalize_notice = Some(EqualizeNotice {
            seq: NOTICE_SEQ.fetch_add(1, Ordering::Relaxed),
            outcome,
        });
    }

    pub(super) fn equalize_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ocr_reading = self.ocr_reading(cx);
        let (generation, instructions, total, doc_page_count) = {
            let Some(dialog) = self.equalize_dialog() else {
                return;
            };
            if dialog.is_running() {
                return;
            }
            let Some(instructions) = dialog.build_instructions() else {
                dialog.error_key = Some("equalizeSizes.invalidTarget");
                cx.notify();
                return;
            };
            if instructions.is_empty() {
                dialog.error_key = Some("equalizeSizes.nothingSelected");
                cx.notify();
                return;
            }
            if ocr_reading {
                return self.ask_after_ocr(AfterOcr::Equalize, cx);
            }
            let total = instructions.len() as u32;
            (
                dialog.targets.generation,
                instructions,
                total,
                dialog.total_pages as u32,
            )
        };
        let (Some(shared), Some(pages)) = (self.shared().cloned(), self.pdf_pages()) else {
            return;
        };
        let touched: Vec<u32> = instructions.iter().map(|i| i.page_index).collect();
        let op = PageOp::EqualizeSizes {
            pages: touched.clone(),
            instructions,
        };
        let stop = Stop::default();
        let progress_shared = Arc::new(std::sync::Mutex::new((0u32, total)));
        let progress_writer = progress_shared.clone();
        let started = shared.update(cx, |shared, cx| {
            shared.run_pages_cancellable(
                op,
                pages,
                generation,
                stop.clone(),
                move |at| {
                    if let PageProgress::Steps(completed, tot) = at
                        && let Ok(mut guard) = progress_writer.lock()
                    {
                        *guard = (completed, tot.max(1));
                    }
                },
                cx,
            )
        });
        let task = match started {
            Ok(task) => task,
            Err(error) => {
                if let Some(dialog) = self.equalize_dialog() {
                    dialog.error_key = Some(equalize_error_key(&error));
                }
                self.page_op_failed("equalizeSizes", &error, cx);
                cx.notify();
                return;
            }
        };
        let run_id = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        if let Some(dialog) = self.equalize_dialog() {
            dialog.error_key = None;
            dialog.state = State::Running {
                run_id,
                stop,
                completed: 0,
                total,
            };
        }
        self.record(json!({
            "event": "page-operation",
            "operation": "equalizeSizes",
            "pages": touched.iter().map(|p| p + 1).collect::<Vec<_>>(),
        }));
        cx.notify();
        // Reopening the new pages replaces the reader before this task may settle.
        let owner = shared.entity_id();

        let focus_after = self.controls.dialog.as_ref().map(|d| d.previous.clone());
        let window_handle = window.window_handle();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(40))
                    .await;
                let (completed, tot) = progress_shared.lock().map(|g| *g).unwrap_or((0, total));
                let keep_polling = this
                    .update(cx, |viewer, cx| {
                        if viewer.shared().map(Entity::entity_id) != Some(owner) {
                            return false;
                        }
                        let Some(dialog) = viewer.equalize_dialog() else {
                            return false;
                        };
                        if let State::Running {
                            run_id: active_run,
                            completed: c,
                            total: t,
                            ..
                        } = &mut dialog.state
                            && *active_run == run_id
                        {
                            if *c != completed || *t != tot {
                                *c = completed;
                                *t = tot;
                                cx.notify();
                            }
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();

        let run = EqualizeRun {
            owner,
            run_id,
            total,
            doc_page_count,
            focus_after,
            window_handle,
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_equalize_result(run, result, cx);
            });
        })
        .detach();
    }

    fn finish_equalize_result(
        &mut self,
        run: EqualizeRun,
        result: Result<Paged, crate::engine::Error>,
        cx: &mut Context<Self>,
    ) {
        if self.shared().map(Entity::entity_id) != Some(run.owner) {
            return;
        }
        let Some(dialog) = self.equalize_dialog() else {
            return;
        };
        if !matches!(dialog.state, State::Running { run_id, .. } if run_id == run.run_id) {
            return;
        }
        if result.is_ok() {
            self.controls.dialog = None;
            if let Some(prev) = run.focus_after {
                let _ = run
                    .window_handle
                    .update(cx, |_, window, cx| window.focus(&prev, cx));
            }
            self.editor.feedback_key("");
        }
        match result {
            Ok(Paged::Equalized { changed, outcome }) => {
                self.record_equalize_outcome(outcome);
                self.record(json!({
                    "event": if changed {
                        "page-operation-done"
                    } else {
                        "page-operation-unchanged"
                    },
                    "operation": "equalizeSizes",
                    "resized": outcome.resized,
                    "skipped": outcome.skipped,
                    "skippedPattern": outcome.skipped_pattern,
                }));
            }
            Ok(Paged::Done { .. }) => {
                self.record_equalize_outcome(EqualizeOutcome {
                    resized: run.total,
                    skipped: run.doc_page_count.saturating_sub(run.total),
                    skipped_pattern: 0,
                });
                self.record(json!({
                    "event": "page-operation-done",
                    "operation": "equalizeSizes",
                }));
            }
            Ok(Paged::Unchanged) => {
                self.record_equalize_outcome(EqualizeOutcome {
                    resized: 0,
                    skipped: run.doc_page_count,
                    skipped_pattern: 0,
                });
                self.record(json!({
                    "event": "page-operation-unchanged",
                    "operation": "equalizeSizes",
                }));
            }
            Err(error) if error.code == "cancelled" => {
                if let Some(dialog) = self.equalize_dialog() {
                    dialog.state = State::Choosing;
                }
                self.record(json!({
                    "event": "page-operation-cancelled",
                    "operation": "equalizeSizes",
                }));
            }
            Err(error) => {
                if let Some(dialog) = self.equalize_dialog() {
                    dialog.state = State::Choosing;
                    dialog.error_key = Some(equalize_error_key(&error));
                }
                self.page_op_failed("equalizeSizes", &error, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn equalize_overlay(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(dialog) = self.equalize_dialog() {
            dialog.sync_locale(cx);
        }
        let Some(dialog) = self.controls.dialog.as_ref() else {
            return div().into_any_element();
        };
        let Panel::Equalize(eq) = &dialog.panel else {
            return div().into_any_element();
        };
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let pad = move |s: f32| px(s * scale);
        let view = cx.entity();
        let title = text(cx, "equalizeSizes.dialogTitle");

        // Running state: progress bar + Cancel button.
        if let State::Running {
            completed, total, ..
        } = &eq.state
        {
            let completed = *completed;
            let total = (*total).max(1);
            let fraction = completed as f32 / total as f32;
            let progress_label = text(cx, "equalizeSizes.progress")
                .replace("{completed}", &completed.to_string())
                .replace("{total}", &total.to_string());
            let cancel_action = {
                let view = view.clone();
                move |_: &mut Window, cx: &mut App| {
                    view.update(cx, |viewer, cx| {
                        if let Some(eq) = viewer.equalize_dialog() {
                            eq.stop();
                        }
                        cx.notify();
                    });
                }
            };
            return ui::Dialog::new(&dialog.focus, title)
                .width(480.)
                .keyboard(false)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(pad(tokens::SPACE_6XL))
                        .child(
                            div()
                                .text_size(pad(tokens::FONT_SIZE_SM))
                                .text_color(theme.text)
                                .child(progress_label.clone()),
                        )
                        .child(
                            ProgressBar::new("equalize-progress", progress_label)
                                .value(Some(fraction)),
                        ),
                )
                .button(DialogButton::secondary(
                    text(cx, "common.cancel"),
                    cancel_action,
                ))
                .into_any_element();
        }

        let unit = eq.unit;
        let unit_label = text(cx, unit_label_key(unit));
        let decimal_sep = decimal_separator(cx);
        let palette = crate::ui::contrast::palette(active.dark);
        let apply_count = eq.apply_page_count();
        let target_valid = eq.target_size().is_some();

        let mut body = div().flex().flex_col().gap(pad(tokens::SPACE_6XL));

        // All-equal notice: keep target selector active (covers all-Letter -> A4).
        if eq.all_equal {
            let (mc_w, mc_h) = eq.most_common_size();
            let notice = text(cx, "equalizeSizes.allEqual").replace(
                "{size}",
                &format_size_in_unit(mc_w, mc_h, unit, &unit_label, decimal_sep),
            );
            body = body.child(
                div()
                    .px(pad(tokens::SPACE_6XL))
                    .py(pad(tokens::SPACE_3XL))
                    .rounded(pad(tokens::CONTROL_RADIUS))
                    .bg(theme.chrome)
                    .border_1()
                    .border_color(theme.border)
                    .text_size(pad(tokens::FONT_SIZE_SM))
                    .text_color(theme.text)
                    .whitespace_normal()
                    .child(notice),
            );
        }

        // Target Select + Units SegmentedControl row.
        let unit_control = SegmentedControl::new(
            "equalize-units",
            text(cx, "equalizeSizes.unitLabel"),
            vec![
                SegmentOption::new(Unit::Mm, text(cx, "equalizeSizes.unitMm")),
                SegmentOption::new(Unit::In, text(cx, "equalizeSizes.unitIn")),
                SegmentOption::new(Unit::Pt, text(cx, "equalizeSizes.unitPt")),
            ],
            unit,
        )
        .on_change({
            let view = view.clone();
            move |next, window, cx| {
                view.update(cx, |viewer, cx| {
                    if let Some(eq) = viewer.equalize_dialog() {
                        eq.set_unit(next, window, cx);
                    }
                    cx.notify();
                });
            }
        });

        let target_row = div()
            .flex()
            .items_center()
            .gap(pad(tokens::SPACE_6XL))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(pad(tokens::SPACE_SM))
                    .child(
                        div()
                            .text_size(pad(tokens::FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(text(cx, "equalizeSizes.targetSize")),
                    )
                    .child(ui::select(
                        &eq.target_select,
                        "equalize-target-select",
                        text(cx, "equalizeSizes.targetSize"),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(pad(tokens::SPACE_SM))
                    .child(
                        div()
                            .text_size(pad(tokens::FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(text(cx, "equalizeSizes.unitLabel")),
                    )
                    .child(unit_control),
            );
        body = body.child(target_row);

        if eq.target == TargetChoice::Custom {
            let dimensions = [
                (
                    "equalize-custom-width",
                    "equalizeSizes.customWidth",
                    eq.most_common.0,
                ),
                (
                    "equalize-custom-height",
                    "equalizeSizes.customHeight",
                    eq.most_common.1,
                ),
            ];
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(pad(tokens::SPACE_6XL))
                    .children(eq.dimensions.iter().zip(eq.custom_pt).zip(dimensions).map(
                        |((number, custom), (id, key, pt))| {
                            let label = text(cx, key);
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(pad(tokens::SPACE_SM))
                                .child(
                                    div()
                                        .text_size(pad(tokens::FONT_SIZE_XS))
                                        .text_color(theme.muted)
                                        .child(format!("{label} ({unit_label})")),
                                )
                                .child(
                                    ui::number_field(number, id, label, "", "", cx)
                                        .steppers(false)
                                        .placeholder(format_unit_number(pt, unit, decimal_sep))
                                        .invalid(admitted(custom).is_none()),
                                )
                        },
                    )),
            );
        }

        // At most 6 result-category rows, each with an inline Resize / Leave alone
        // SegmentedControl and an expandable virtualized list of separate sizes.
        let mut categories_col = div().flex().flex_col().gap(pad(tokens::SPACE_3XL));
        let resize_label = text(cx, "equalizeSizes.actionResize");
        let leave_label = text(cx, "equalizeSizes.actionLeave");

        for (cat_idx, cat) in eq.categories.iter().enumerate() {
            let count_str = page_count_label(cat.page_count, cx);
            let range_str = format_size_range(
                cat.min_w,
                cat.max_w,
                cat.min_h,
                cat.max_h,
                unit,
                &unit_label,
                decimal_sep,
            );
            let pages_str = page_list_label(cat.page_count, &cat.sample_pages, cx);
            let category_title = text(cx, cat.kind.label_key());
            let bucket_count = cat.bucket_indices.len();

            let mut header_row = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(pad(tokens::SPACE_6XL))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(pad(2.))
                        .child(
                            div()
                                .text_size(pad(tokens::FONT_SIZE_SM))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.strong)
                                .whitespace_normal()
                                .child(category_title),
                        )
                        .child(
                            div()
                                .text_size(pad(tokens::FONT_SIZE_XS))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(format!("{count_str} · {range_str} · {pages_str}")),
                        ),
                );

            if cat.kind.is_actionable() {
                let action_control = SegmentedControl::new(
                    ("equalize-cat-action", cat_idx),
                    text(cx, cat.kind.label_key()),
                    vec![
                        SegmentOption::new(GroupAction::Resize, resize_label.clone()),
                        SegmentOption::new(GroupAction::Leave, leave_label.clone()),
                    ],
                    cat.action,
                )
                .on_change({
                    let view = view.clone();
                    move |next, _, cx| {
                        view.update(cx, |viewer, cx| {
                            if let Some(eq) = viewer.equalize_dialog()
                                && let Some(cat) = eq.categories.get_mut(cat_idx)
                            {
                                cat.action = next;
                                eq.error_key = None;
                            }
                            cx.notify();
                        });
                    }
                });
                header_row = header_row.child(div().flex_none().child(action_control));
            }

            let mut card = div()
                .flex()
                .flex_col()
                .gap(pad(tokens::SPACE_3XL))
                .px(pad(tokens::SPACE_6XL))
                .py(pad(tokens::SPACE_3XL))
                .rounded(pad(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.border)
                .bg(theme.chrome)
                .child(header_row);

            if bucket_count > 1 {
                let toggle_label = if cat.expanded {
                    text(cx, "equalizeSizes.hideSizes")
                } else {
                    text(cx, "equalizeSizes.showSizes")
                        .replace("{count}", &bucket_count.to_string())
                };
                let kind = cat.kind;
                let mut disclosure = Disclosure::new(
                    ("equalize-cat-expand", kind as usize),
                    toggle_label,
                    cat.expanded,
                    {
                        let view = view.clone();
                        move |open, _, cx| {
                            view.update(cx, |viewer, cx| {
                                if let Some(eq) = viewer.equalize_dialog()
                                    && let Some(cat) =
                                        eq.categories.iter_mut().find(|cat| cat.kind == kind)
                                {
                                    cat.expanded = open;
                                }
                                cx.notify();
                            });
                        }
                    },
                )
                .full_width(false);

                if cat.expanded {
                    const MAX_VISIBLE_ROWS: usize = 6;
                    let row_h = 26.0 * scale;
                    let list_h = (bucket_count.min(MAX_VISIBLE_ROWS) as f32) * row_h;
                    let has_more = bucket_count > MAX_VISIBLE_ROWS;
                    let unit_lbl = unit_label.clone();
                    let list = uniform_list(
                        ("equalize-cat-sizes", cat_idx),
                        bucket_count,
                        cx.processor(move |viewer, range: std::ops::Range<usize>, _window, cx| {
                            let Some(Dialog {
                                panel: Panel::Equalize(eq),
                                ..
                            }) = viewer.controls.dialog.as_ref()
                            else {
                                return Vec::new();
                            };
                            let Some(cat) = eq.categories.get(cat_idx) else {
                                return Vec::new();
                            };
                            let total_rows = cat.bucket_indices.len();
                            range
                                .map(|row_idx| {
                                    let bi = cat.bucket_indices[row_idx];
                                    let bucket = &eq.buckets[bi];
                                    let size_s = format_size_in_unit(
                                        bucket.width,
                                        bucket.height,
                                        unit,
                                        &unit_lbl,
                                        decimal_sep,
                                    );
                                    let cnt_s = page_count_label(bucket.pages.len(), cx);
                                    let pp_s = page_list_label(
                                        bucket.pages.len(),
                                        &format_page_list(&bucket.pages, 4),
                                        cx,
                                    );
                                    let mut row = div()
                                        .w_full()
                                        .h(px(row_h))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(pad(tokens::SPACE_6XL))
                                        .px(pad(tokens::SPACE_SM))
                                        .text_size(pad(tokens::FONT_SIZE_XS));
                                    if row_idx + 1 < total_rows {
                                        row = row
                                            .border_b_1()
                                            .border_color(theme.border.opacity(0.45));
                                    }
                                    row.child(
                                        div().flex_none().text_color(theme.strong).child(size_s),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(theme.muted)
                                            .child(format!("{cnt_s} · {pp_s}")),
                                    )
                                    .into_any_element()
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&cat.scroll)
                    .flex_1()
                    .min_w_0()
                    .h(px(list_h));

                    let mut list_box = div()
                        .w_full()
                        .h(px(list_h))
                        .flex()
                        .items_stretch()
                        .gap(pad(tokens::SPACE_SM))
                        .child(list);

                    if has_more {
                        let base = &cat.scroll.0.borrow().base_handle;
                        let max_y = f32::from(base.max_offset().y).max(1.0);
                        let cur_y = (-f32::from(base.offset().y)).clamp(0.0, max_y);
                        let thumb_h = (list_h * (MAX_VISIBLE_ROWS as f32 / bucket_count as f32))
                            .clamp(18.0 * scale, list_h);
                        let thumb_top = (list_h - thumb_h) * (cur_y / max_y);
                        let thumb_color: gpui::Hsla = gpui::rgba(palette.scrollbar_thumb).into();
                        let track_color = theme.border.opacity(0.35);
                        list_box = list_box.child(
                            div()
                                .flex_none()
                                .relative()
                                .w(pad(6.))
                                .h(px(list_h))
                                .rounded(pad(3.))
                                .bg(track_color)
                                .child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .top(px(thumb_top))
                                        .h(px(thumb_h))
                                        .rounded(pad(3.))
                                        .bg(thumb_color),
                                ),
                        );
                    }

                    disclosure = disclosure.child(
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt(pad(tokens::SPACE_SM))
                            .child(list_box),
                    );
                }
                card = card.child(disclosure);
            }

            categories_col = categories_col.child(card);
        }
        body = body.child(categories_col);

        // Summary line or localized error banner.
        if let Some(err_key) = eq.error_key {
            body = body.child(
                div()
                    .px(pad(tokens::SPACE_6XL))
                    .py(pad(tokens::SPACE_3XL))
                    .rounded(pad(tokens::CONTROL_RADIUS))
                    .bg(theme.error.opacity(0.12))
                    .border_1()
                    .border_color(theme.error.opacity(0.4))
                    .text_size(pad(tokens::FONT_SIZE_XS))
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(text(cx, err_key)),
            );
        } else if !target_valid {
            body = body.child(
                div()
                    .text_size(pad(tokens::FONT_SIZE_XS))
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(text(cx, "equalizeSizes.invalidTarget")),
            );
        } else if apply_count > 0 {
            let summary = if apply_count == 1 {
                text(cx, "equalizeSizes.summaryOne")
            } else {
                text(cx, "equalizeSizes.summaryMany").replace("{count}", &apply_count.to_string())
            };
            body = body.child(
                div()
                    .text_size(pad(tokens::FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .child(summary),
            );
        }

        let apply_action = {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |viewer, cx| viewer.equalize_apply(window, cx));
            }
        };
        let dismiss_action = {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
            }
        };

        ui::Dialog::new(&dialog.focus, title)
            .description(text(cx, "equalizeSizes.dialogDescription"))
            .width(580.)
            .keyboard(false)
            .on_dismiss(text(cx, "common.close"), dismiss_action.clone())
            .child(body)
            .button(
                DialogButton::primary(text(cx, "equalizeSizes.apply"), apply_action)
                    .disabled(apply_count == 0),
            )
            .button(DialogButton::secondary(
                text(cx, "common.close"),
                dismiss_action,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn an_extreme_page_cannot_outvote_two_normal_pages_for_the_equalize_target() {
        let normal = (600.0, 800.0);
        for extreme in [(1e19, 800.0), (600.0, 1e19), (1e19, 1e19)] {
            let (_, target, all_equal) = bucket_pages(&[extreme, normal, normal], &[]);
            assert!(!all_equal);
            assert_eq!(target, normal);
        }
    }

    #[test]
    fn most_common_excludes_viewport_pages_and_breaks_ties_by_first_appearance() {
        let sizes = vec![
            (600.0, 800.0),
            (500.0, 700.0),
            (500.0, 700.0),
            (600.0, 800.0),
        ];
        let (_, mc, all_equal) = bucket_pages(&sizes, &[]);
        assert_eq!(mc, (600.0, 800.0));
        assert!(!all_equal);

        // When pages 0 and 3 have /VP, the non-VP size (500x700) wins as most common.
        let (_, mc_vp, _) = bucket_pages(&sizes, &[0, 3]);
        assert_eq!(mc_vp, (500.0, 700.0));
    }

    #[gpui::test]
    fn a_repeated_result_keeps_its_message_and_starts_its_time_again(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("equalize-again", cx);
        let [first, second] = [(); 2].map(|()| {
            view.update(cx, |viewer, cx| {
                viewer.record_equalize_outcome(EqualizeOutcome {
                    resized: 2,
                    ..Default::default()
                });
                viewer.equalize_toast("tab", &cx.entity(), cx).unwrap()
            })
        });
        assert_eq!(first.id, second.id, "the message stays in its place");
        assert_ne!(first.revision, second.revision, "its time starts again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn changing_units_keeps_page_choices_and_expanded_categories(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("equalize-units", cx);
        cx.update(|window, cx| {
            view.update(cx, |_, cx| {
                let page = |width, height| PageBox {
                    view_box: [0.0, 0.0, width, height],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let pages = [page(600., 800.), page(300., 400.), page(800., 600.)];
                let targets = Targets {
                    pages: vec![0, 1, 2],
                    generation: 0,
                };
                let mut dialog = EqualizeDialog::new(targets, &pages, &[], cx);
                dialog.set_unit(Unit::Mm, window, cx);
                for cat in &mut dialog.categories {
                    match cat.kind {
                        GroupKind::SameShape => {
                            cat.action = GroupAction::Leave;
                            cat.expanded = true;
                        }
                        GroupKind::DifferentOrientation => cat.action = GroupAction::Resize,
                        _ => {}
                    }
                }
                for unit in [Unit::In, Unit::Mm] {
                    dialog.set_unit(unit, window, cx);
                    let same_shape = dialog
                        .categories
                        .iter()
                        .find(|cat| cat.kind == GroupKind::SameShape)
                        .unwrap();
                    assert!(same_shape.expanded);
                    let instructions = dialog.build_instructions().unwrap();
                    assert_eq!(instructions.len(), 1);
                    assert_eq!(instructions[0].page_index, 2);
                }
            });
        });
    }

    #[gpui::test]
    fn changing_units_never_changes_a_custom_target(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};
        use gpui::EntityInputHandler as _;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("equalize-custom", cx);
        let height = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                let action = Action::EqualizePageSizes;
                viewer.dispatch(action, Origin::Toolbar, target, window, cx);
                let dialog = viewer.equalize_dialog().unwrap();
                dialog.target = TargetChoice::Custom;
                dialog.set_unit(Unit::Pt, window, cx);
                dialog.most_common.1
            })
        });
        for typed in ["612.25", "1.01"] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let width = &viewer.equalize_dialog().unwrap().dimensions[0];
                    let field = width.read(cx).field().clone();
                    field.update(cx, |field, cx| {
                        field.clear_text(cx);
                        field.replace_text_in_range(None, typed, window, cx);
                    });
                });
            });
            for unit in [Unit::In, Unit::Mm, Unit::Pt] {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        let dialog = viewer.equalize_dialog().unwrap();
                        dialog.set_unit(unit, window, cx);
                    });
                });
                cx.update(|_, cx| {
                    view.update(cx, |viewer, _| {
                        let target = viewer.equalize_dialog().unwrap().target_size();
                        assert_eq!(target, Some((typed.parse().unwrap(), height)), "{unit:?}");
                    });
                });
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_decimal_accepts_dot_and_comma_and_converts_units() {
        assert_eq!(parse_decimal("210"), Some(210.0));
        assert_eq!(parse_decimal("210.5"), Some(210.5));
        assert_eq!(parse_decimal(" 210,5 "), Some(210.5));
        assert_eq!(parse_decimal("8,5"), Some(8.5));
        for grouped in ["1 000,5", "1\u{a0}000,5", "1\u{202f}000.5"] {
            assert_eq!(parse_decimal(grouped), Some(1000.5), "{grouped}");
        }
        assert_eq!(parse_decimal("210,5,1"), None);
        assert_eq!(parse_decimal("0"), None);
        assert_eq!(parse_decimal("-10"), None);
        assert_eq!(parse_decimal("abc"), None);

        assert_eq!(default_unit("en"), Unit::In);
        assert_eq!(default_unit("en-US"), Unit::In);
        assert_eq!(default_unit("de"), Unit::Mm);
        assert_eq!(default_unit("ru"), Unit::Mm);

        // 210 mm x 297 mm -> ~595.28 x 841.89 pt
        let (w, h) = target_size_for(
            TargetChoice::Custom,
            A4_PORTRAIT,
            ["210,0", "297,0"].map(|typed| Some(Unit::Mm.unit_to_points(parse_decimal(typed)?))),
        )
        .unwrap();
        assert!((w - 595.28).abs() < 0.1);
        assert!((h - 841.89).abs() < 0.1);

        // 8,5 x 11 in -> 612 x 792 pt
        let (lw, lh) = target_size_for(
            TargetChoice::Custom,
            A4_PORTRAIT,
            ["8,5", "11"].map(|typed| Some(Unit::In.unit_to_points(parse_decimal(typed)?))),
        )
        .unwrap();
        assert!((lw - 612.0).abs() < 0.01);
        assert!((lh - 792.0).abs() < 0.01);
    }

    #[test]
    fn formats_compact_page_lists_and_size_ranges() {
        assert_eq!(format_page_list(&[0, 1, 2, 5, 7, 8], 5), "1–3, 6, 8–9");
        assert_eq!(format_page_list(&[2, 0, 1, 0], 5), "1–3");
        assert_eq!(format_page_list(&[0, 0, 1], 5), "1–2");
        assert_eq!(format_page_list(&[0, 2, 4, 6, 8, 10], 3), "1, 3, 5, …");
        assert_eq!(
            format_size_range(595.28, 595.28, 841.89, 841.89, Unit::Mm, "mm", "."),
            "210 × 297 mm"
        );
        assert_eq!(
            format_size_range(595.28, 612.0, 792.0, 841.89, Unit::In, "in", "."),
            "8.27 × 11 – 8.5 × 11.69 in"
        );
        assert_eq!(
            format_size_range(594.0, 612.0, 792.0, 841.0, Unit::Mm, "мм", ","),
            "209,6 × 279,4 – 215,9 × 296,7 мм"
        );
    }

    #[test]
    fn equalize_rounds_a_length_as_crop_does() {
        let strings = crate::shell::catalog::Strings::default();
        let crop = |pt, unit: Unit| {
            strings.format_decimal(unit.points_to_unit(pt), unit.max_fraction_digits().into())
        };
        // 72.36 pt is 1.005 in, which a binary product rounds down to 1.
        assert_eq!(format_unit_number(72.36, Unit::In, "."), "1.01");
        // 594 pt is 209.55 mm, which the division leaves just below the half.
        assert_eq!(crop(594.0, Unit::Mm), "209.6");
        for unit in [Unit::Mm, Unit::In, Unit::Pt] {
            for pt in [0.04, 72.0, 72.36, 594.0, 595.28, 841.89] {
                assert_eq!(format_unit_number(pt, unit, "."), crop(pt, unit), "{pt}");
            }
        }
    }

    #[test]
    fn categories_classify_all_six_kinds_with_expected_defaults() {
        // Target = A4 (595.28 x 841.89)
        let sizes = vec![
            (595.28, 841.89), // MatchesTarget
            (595.28, 841.89), // MatchesTarget (most common)
            (4762.2, 6735.1), // SameShape (8x wrong DPI) -> Resize
            (612.0, 792.0),   // SlightlyDifferent (Letter) -> Resize
            (841.89, 595.28), // DifferentOrientation -> Leave
            (595.28, 1400.0), // DifferentShape (>35%) -> Leave
            (1200.0, 1600.0), // MeasurementViewport (/VP) -> Leave
        ];
        let (buckets, mc, all_equal) = bucket_pages(&sizes, &[6]);
        assert!(!all_equal);
        let cats = build_categories(&buckets, mc.0, mc.1);
        assert_eq!(cats.len(), 6);
        assert_eq!(cats[0].kind, GroupKind::MatchesTarget);
        assert_eq!(cats[0].action, GroupAction::Leave);
        assert_eq!(cats[1].kind, GroupKind::SameShape);
        assert_eq!(cats[1].action, GroupAction::Resize);
        assert_eq!(cats[2].kind, GroupKind::SlightlyDifferent);
        assert_eq!(cats[2].action, GroupAction::Resize);
        assert_eq!(cats[3].kind, GroupKind::DifferentOrientation);
        assert_eq!(cats[3].action, GroupAction::Leave);
        assert_eq!(cats[4].kind, GroupKind::DifferentShape);
        assert_eq!(cats[4].action, GroupAction::Leave);
        assert_eq!(cats[5].kind, GroupKind::MeasurementViewport);
        assert_eq!(cats[5].action, GroupAction::Leave);

        let instr = build_instructions_from_categories(&buckets, &cats, mc.0, mc.1);
        assert_eq!(instr.len(), 2);
        assert_eq!(instr[0].page_index, 2);
        assert_eq!(instr[1].page_index, 3);
    }

    #[test]
    fn all_equal_letter_enables_apply_when_target_changes_to_a4() {
        let sizes = vec![LETTER_PORTRAIT; 5];
        let (buckets, mc, all_equal) = bucket_pages(&sizes, &[]);
        assert!(all_equal);
        let cats_same = build_categories(&buckets, mc.0, mc.1);
        assert_eq!(cats_same.len(), 1);
        assert_eq!(cats_same[0].kind, GroupKind::MatchesTarget);
        assert!(build_instructions_from_categories(&buckets, &cats_same, mc.0, mc.1).is_empty());

        let (a4_w, a4_h) = target_size_for(TargetChoice::A4, mc, [None; 2]).unwrap();
        let cats_a4 = build_categories(&buckets, a4_w, a4_h);
        assert_eq!(cats_a4.len(), 1);
        assert_eq!(cats_a4[0].kind, GroupKind::SlightlyDifferent);
        assert_eq!(cats_a4[0].action, GroupAction::Resize);
        let instr = build_instructions_from_categories(&buckets, &cats_a4, a4_w, a4_h);
        assert_eq!(instr.len(), 5);
    }

    #[test]
    fn equalize_2280_distinct_sizes_groups_into_at_most_six_categories_and_builds_instructions() {
        // 2,280 pages, every single page a distinct 1-pt size (scan-like jitter + outliers + landscape + VP).
        let sizes: Vec<(f64, f64)> = (0..2280u32)
            .map(|i| match i {
                0..=1999 => (580.0 + (i % 40) as f64, 820.0 + (i / 40) as f64),
                2000..=2199 => (612.0 + (i - 2000) as f64, 720.0 + ((i - 2000) % 50) as f64),
                2200..=2249 => (842.0 + (i - 2200) as f64, 595.0),
                _ => (400.0 + (i - 2250) as f64, 1500.0),
            })
            .collect();
        let vp_pages = [2278u32, 2279u32];

        let (buckets, mc, all_equal) = bucket_pages(&sizes, &vp_pages);
        assert!(!all_equal);
        assert_eq!(buckets.len(), 2280, "all 2,280 pages have distinct sizes");

        let mut cats = build_categories(&buckets, mc.0, mc.1);
        assert!(cats.len() <= 6, "must produce at most 6 category rows");
        let total_counted: usize = cats.iter().map(|c| c.page_count).sum();
        assert_eq!(total_counted, 2280);
        let total_buckets: usize = cats.iter().map(|c| c.bucket_indices.len()).sum();
        assert_eq!(total_buckets, 2280);

        // Verify toggling one category off excludes all its pages from instructions.
        let same_shape_pages = cats
            .iter()
            .find(|c| c.kind == GroupKind::SameShape)
            .map(|c| c.page_count)
            .unwrap_or(0);
        let before_count = build_instructions_from_categories(&buckets, &cats, mc.0, mc.1).len();
        if let Some(cat) = cats.iter_mut().find(|c| c.kind == GroupKind::SameShape) {
            cat.action = GroupAction::Leave;
        }
        let after_count = build_instructions_from_categories(&buckets, &cats, mc.0, mc.1).len();
        assert_eq!(before_count - after_count, same_shape_pages);
    }

    #[test]
    fn equalize_21601_distinct_sizes_buckets_and_classifies_fast() {
        let sizes: Vec<(f64, f64)> = (0..21_601u32)
            .map(|i| {
                let dx = (i % 150) as f64;
                let dy = (i / 150) as f64;
                (550.0 + dx, 780.0 + dy)
            })
            .collect();
        let start = Instant::now();
        let (buckets, mc, _) = bucket_pages(&sizes, &[21_600]);
        let cats = build_categories(&buckets, mc.0, mc.1);
        let reclass_start = Instant::now();
        let cats_a4 = build_categories(&buckets, A4_PORTRAIT.0, A4_PORTRAIT.1);
        let reclass_ms = reclass_start.elapsed().as_secs_f64() * 1000.0;
        let total_ms = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[equalize perf] 21,601 distinct sizes: buckets={}, total={total_ms:.2}ms, reclassify={reclass_ms:.2}ms",
            buckets.len()
        );
        assert_eq!(buckets.len(), 21_601);
        assert!(cats.len() <= 6);
        assert!(cats_a4.len() <= 6);
        assert_eq!(cats_a4.iter().map(|c| c.page_count).sum::<usize>(), 21_601);
        // Must stay linear-fast (O(N)) even in unoptimized debug builds under load.
        assert!(
            total_ms < 2000.0,
            "21,601-page bucketing + classification took {total_ms:.2}ms (expected <2000ms)"
        );
    }

    #[test]
    fn most_common_clusters_pages_within_one_point_tolerance() {
        // 6 A4-ish scan pages jittered by ±1 pt must beat 2 identical Letter pages.
        let sizes = [
            (594.0, 841.0),
            (595.0, 842.0),
            (596.0, 843.0),
            (595.0, 841.0),
            (594.0, 842.0),
            (596.0, 842.0),
            (612.0, 792.0),
            (612.0, 792.0),
        ];
        let (buckets, mc, all_equal) = bucket_pages(&sizes, &[]);
        assert!(!all_equal);
        assert_eq!(mc, (595.0, 842.0));
        let cats = build_categories(&buckets, mc.0, mc.1);
        let matched = cats
            .iter()
            .find(|c| c.kind == GroupKind::MatchesTarget)
            .expect("MatchesTarget category");
        assert_eq!(matched.page_count, 6);
    }

    #[test]
    fn equalize_error_key_maps_engine_errors_to_localized_catalog_keys() {
        let err = crate::engine::Error::new("engine", "Raw English engine failure detail");
        assert_eq!(equalize_error_key(&err), "errors.pageOps.equalizeSizes");
        let busy = crate::engine::Error::new("busy", "errors.pageOps.prepare");
        assert_eq!(equalize_error_key(&busy), "errors.pageOps.prepare");
        let other_busy = crate::engine::Error::new("busy", "another job running");
        assert_eq!(
            equalize_error_key(&other_busy),
            "pageOps.operationInProgress"
        );
        let stale = crate::engine::Error::new("stale", "changed");
        assert_eq!(equalize_error_key(&stale), "errors.pageOps.changed");
    }

    #[gpui::test]
    fn equalize_completion_only_updates_its_own_document_and_dialog(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("equalize-completion", cx);
        cx.update(|window, cx| {
            let window_handle = window.window_handle();
            view.update(cx, |viewer, cx| {
                let owner = viewer.shared().unwrap().entity_id();
                let run = |owner, run_id| EqualizeRun {
                    owner,
                    run_id,
                    total: 2,
                    doc_page_count: 2,
                    focus_after: None,
                    window_handle,
                };
                viewer.show_panel(Panel::ClearRecent, window, cx);
                viewer.finish_equalize_result(run(owner, 1), Ok(Paged::Unchanged), cx);
                assert!(matches!(
                    viewer.controls.dialog.as_ref().map(|d| &d.panel),
                    Some(Panel::ClearRecent)
                ));

                let pages = &viewer.document.as_ref().unwrap().pages;
                let targets = Targets {
                    pages: (0..pages.len() as u32).collect(),
                    generation: 0,
                };
                let mut eq = EqualizeDialog::new(targets, pages, &[], cx);
                eq.state = State::Running {
                    run_id: 2,
                    stop: Stop::default(),
                    completed: 1,
                    total: 2,
                };
                viewer.show_panel(Panel::Equalize(Box::new(eq)), window, cx);
                viewer.editor.feedback_key("errors.pageOps.prepare");
                for (id, token) in [(view.entity_id(), 2), (owner, 1)] {
                    for result in [
                        Ok(Paged::Unchanged),
                        Err(crate::engine::Error::new("engine", "old run failed")),
                    ] {
                        viewer.finish_equalize_result(run(id, token), result, cx);
                        assert!(viewer.equalize_dialog().unwrap().is_running());
                        assert!(viewer.controls.equalize_notice.is_none());
                        assert_eq!(
                            viewer.editor.feedback_state().map(|n| n.key()),
                            Some("errors.pageOps.prepare")
                        );
                    }
                }
                // Force the refresh to win the race with the completion callback.
                let run = run(owner, 2);
                let old = viewer.document.as_ref().unwrap();
                let next = old.id + 1;
                let opened = cx
                    .global::<crate::workspace::session::Session>()
                    .readers
                    .inert_pdf_pages(old.path.clone(), old.pages.clone());
                drop(viewer.close_session_for_reopen());
                viewer.next_document = next;
                viewer.opened(next, Ok(opened), cx);
                assert_eq!(viewer.document.as_ref().unwrap().id, next);
                viewer.finish_equalize_result(run, Ok(Paged::Unchanged), cx);
                assert!(viewer.controls.dialog.is_none());
                assert!(viewer.controls.equalize_notice.is_some());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
