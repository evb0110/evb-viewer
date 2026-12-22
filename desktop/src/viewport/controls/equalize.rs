//! Make Pages the Same Size (D49, Next only).
//!
//! Groups pages by visible size, orientation (`±1 pt`), and whether they carry
//! `/VP` measurement viewports. Defaults the target to the most common size
//! (or A4 / Letter / Custom) and classifies every group:
//! - Same shape (`±10%` aspect ratio, same orientation): `Resize` (uniform fit, centred).
//! - Slightly different shape (`10%..35%`, same orientation): `Resize` with a
//!   row notice that blank margins will be added (never stretching or cropping).
//! - Opposite orientation, `>35%` aspect difference, or `/VP` measurement
//!   viewports: `Leave alone` by default (can be toggled to `Resize`).
//!
//! When all pages are already within `1 pt` of each other, the dialog shows that
//! notice while keeping the target selector active, enabling Apply whenever the
//! chosen target differs from the current size (e.g. all-Letter to A4).

use super::{Dialog, Panel, Targets, Viewer};
use crate::{
    layout::PageBox,
    pilot_edit::{EqualizeOutcome, EqualizePage, PageOp, Paged},
    shell::{settings::Settings, theme::Theme},
    ui::{self, DialogButton, ToastItem, ToastLifetime, ToastTone},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, Role,
    SharedString, Window, div, prelude::*, px,
};
use serde_json::json;
use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Grouping tolerance in standard PDF points (1/72 inch).
const SIZE_TOLERANCE_PT: f64 = 1.0;
/// Aspect-ratio tolerance for "same shape" (matches D48's ±10%).
const SAME_SHAPE_ASPECT_RATIO: f64 = 1.10;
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

#[derive(Clone, Copy, Debug)]
pub(super) struct EqualizeNotice {
    seq: u64,
    outcome: EqualizeOutcome,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupKind {
    MatchesTarget,
    SameShape,
    SlightlyDifferent,
    DifferentOrientation,
    DifferentShape,
    MeasurementViewport,
}

impl GroupKind {
    /// True when resizing this group into the target shape adds blank margins.
    fn adds_blank_margins(self, width: f64, height: f64, target_w: f64, target_h: f64) -> bool {
        match self {
            Self::SlightlyDifferent | Self::DifferentOrientation | Self::DifferentShape => true,
            Self::MeasurementViewport => {
                if width <= 0.0 || target_w <= 0.0 {
                    return false;
                }
                let g_aspect = height / width;
                let t_aspect = target_h / target_w;
                (g_aspect / t_aspect).max(t_aspect / g_aspect) > SAME_SHAPE_ASPECT_RATIO
            }
            Self::MatchesTarget | Self::SameShape => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupAction {
    Resize,
    Leave,
}

impl GroupAction {
    fn toggle(self) -> Self {
        match self {
            Self::Resize => Self::Leave,
            Self::Leave => Self::Resize,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetChoice {
    MostCommon,
    A4,
    Letter,
    Custom,
}

impl TargetChoice {
    fn step(self, delta: isize) -> Self {
        const ALL: [TargetChoice; 4] = [
            TargetChoice::MostCommon,
            TargetChoice::A4,
            TargetChoice::Letter,
            TargetChoice::Custom,
        ];
        let idx = ALL.iter().position(|&t| t == self).unwrap_or(0);
        ALL[(idx as isize + delta).rem_euclid(ALL.len() as isize) as usize]
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SizeGroup {
    pub(crate) width: f64,
    pub(crate) height: f64,
    /// True when the pages in this group carry `/VP` measurement viewports.
    pub(crate) has_viewport: bool,
    /// Zero-based page indices belonging to this group across the whole document.
    pub(crate) pages: Vec<u32>,
    pub(crate) kind: GroupKind,
    pub(crate) action: GroupAction,
}

enum State {
    Choosing,
    Running {
        stop: Arc<AtomicBool>,
        completed: u32,
        total: u32,
    },
}

pub(in crate::viewport) struct EqualizeDialog {
    targets: Targets,
    /// Visible `(width, height)` in points for every page (0-based).
    sizes: Vec<(f64, f64)>,
    groups: Vec<SizeGroup>,
    /// True when every page in the document already shares one size within `±1 pt`.
    all_equal: bool,
    /// Most common physical size across all pages (ignoring `/VP` split).
    most_common: (f64, f64),
    target: TargetChoice,
    custom_width: String,
    custom_height: String,
    state: State,
    error: Option<String>,
}

/// Computes visible `(width, height)` in standard 1/72-inch points (after `/Rotate` and `/UserUnit`).
pub(crate) fn visible_size(page: &PageBox) -> (f64, f64) {
    let [x0, y0, x1, y1] = page.view_box;
    let w = (x1 - x0).abs() * page.user_unit;
    let h = (y1 - y0).abs() * page.user_unit;
    if !page.rotation.is_multiple_of(180) {
        (h, w)
    } else {
        (w, h)
    }
}

/// Classifies a group of `(width, height, has_viewport)` relative to `(target_w, target_h)`.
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
    let group_orient = Orientation::of(width, height);
    let target_orient = Orientation::of(target_w, target_h);
    if group_orient.opposite(target_orient) {
        return (GroupKind::DifferentOrientation, GroupAction::Leave);
    }
    let g_aspect = if width > 0.0 { height / width } else { 1.0 };
    let t_aspect = if target_w > 0.0 {
        target_h / target_w
    } else {
        1.0
    };
    let ratio = (g_aspect / t_aspect).max(t_aspect / g_aspect);
    if ratio <= SAME_SHAPE_ASPECT_RATIO {
        (GroupKind::SameShape, GroupAction::Resize)
    } else if ratio <= RESIZE_MAX_ASPECT_RATIO {
        (GroupKind::SlightlyDifferent, GroupAction::Resize)
    } else {
        (GroupKind::DifferentShape, GroupAction::Leave)
    }
}

/// Finds the most common visible page size within `±1 pt` and whether all pages share it.
/// `/VP` measurement-viewport pages do not vote for the default target when ordinary pages
/// exist, and equal-count ties break in favour of the earliest appearing size.
fn most_common_size_and_uniformity(
    sizes: &[(f64, f64)],
    viewport_pages: &[u32],
) -> ((f64, f64), bool) {
    let vp_set: HashSet<u32> = viewport_pages.iter().copied().collect();
    let mut all_buckets: Vec<(f64, f64, usize)> = Vec::new();
    let mut ordinary_buckets: Vec<(f64, f64, usize)> = Vec::new();
    let push_bucket = |buckets: &mut Vec<(f64, f64, usize)>, w: f64, h: f64| {
        if let Some(existing) = buckets.iter_mut().find(|(bw, bh, _)| {
            (*bw - w).abs() <= SIZE_TOLERANCE_PT && (*bh - h).abs() <= SIZE_TOLERANCE_PT
        }) {
            existing.2 += 1;
        } else {
            buckets.push((w, h, 1));
        }
    };
    for (index, &(w, h)) in sizes.iter().enumerate() {
        push_bucket(&mut all_buckets, w, h);
        if !vp_set.contains(&(index as u32)) {
            push_bucket(&mut ordinary_buckets, w, h);
        }
    }
    let all_equal = all_buckets.len() <= 1;
    let voting = if ordinary_buckets.is_empty() {
        all_buckets
    } else {
        ordinary_buckets
    };
    let best = voting
        .into_iter()
        .enumerate()
        .max_by(|(i, a), (j, b)| a.2.cmp(&b.2).then_with(|| j.cmp(i)))
        .map_or(A4_PORTRAIT, |(_, (w, h, _))| (w, h));
    (best, all_equal)
}

/// Groups pages by visible size (`±1 pt`) and `/VP` measurement-viewport presence,
/// sorted by count descending.
pub(crate) fn group_pages(sizes: &[(f64, f64)], viewport_pages: &[u32]) -> Vec<SizeGroup> {
    let vp_set: HashSet<u32> = viewport_pages.iter().copied().collect();
    let (target_w, target_h) = most_common_size_and_uniformity(sizes, viewport_pages).0;
    let mut groups: Vec<SizeGroup> = Vec::new();
    for (index, &(w, h)) in sizes.iter().enumerate() {
        let page = index as u32;
        let has_viewport = vp_set.contains(&page);
        if let Some(existing) = groups.iter_mut().find(|g| {
            g.has_viewport == has_viewport
                && (g.width - w).abs() <= SIZE_TOLERANCE_PT
                && (g.height - h).abs() <= SIZE_TOLERANCE_PT
        }) {
            existing.pages.push(page);
        } else {
            groups.push(SizeGroup {
                width: w,
                height: h,
                has_viewport,
                pages: vec![page],
                kind: GroupKind::MatchesTarget,
                action: GroupAction::Leave,
            });
        }
    }
    groups.sort_by(|a, b| {
        b.pages
            .len()
            .cmp(&a.pages.len())
            .then_with(|| a.pages.first().cmp(&b.pages.first()))
    });
    for group in &mut groups {
        let (kind, action) = classify_group(
            group.width,
            group.height,
            group.has_viewport,
            target_w,
            target_h,
        );
        group.kind = kind;
        group.action = action;
    }
    groups
}

/// Formats 0-based page indices as compact 1-based runs capped at `max_runs` segments.
pub(crate) fn format_page_list(pages: &[u32], max_runs: usize) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut runs = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i] + 1;
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] + 1 == end + 1 {
            i += 1;
            end = pages[i] + 1;
        }
        if start == end {
            runs.push(start.to_string());
        } else {
            runs.push(format!("{start}-{end}"));
        }
        i += 1;
        if runs.len() == max_runs && i < pages.len() {
            runs.push("…".to_owned());
            break;
        }
    }
    runs.join(", ")
}

fn format_dim(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{:.0}", value.round())
    } else {
        format!("{value:.1}")
    }
}

fn format_size(width: f64, height: f64, unit: &str) -> String {
    format!("{} × {} {unit}", format_dim(width), format_dim(height))
}

fn format_scale_factor(width: f64, height: f64, target_w: f64, target_h: f64) -> String {
    let factor = ((width / target_w) + (height / target_h)) * 0.5;
    if factor >= 1.95 {
        format!("{:.0}×", factor.round())
    } else if factor >= 1.05 {
        format!("{factor:.1}×")
    } else {
        format!("{factor:.2}×")
    }
}

impl EqualizeDialog {
    pub(in crate::viewport) fn new(
        targets: Targets,
        pages: &[PageBox],
        viewport_pages: &[u32],
    ) -> Self {
        let sizes: Vec<(f64, f64)> = pages.iter().map(visible_size).collect();
        let (most_common, all_equal) = most_common_size_and_uniformity(&sizes, viewport_pages);
        let groups = group_pages(&sizes, viewport_pages);
        Self {
            targets,
            sizes,
            groups,
            all_equal,
            most_common,
            target: TargetChoice::MostCommon,
            custom_width: format_dim(most_common.0),
            custom_height: format_dim(most_common.1),
            state: State::Choosing,
            error: None,
        }
    }

    pub(super) fn stop(&self) {
        if let State::Running { stop, .. } = &self.state {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// Most common group size (or A4 fallback for empty).
    fn most_common_size(&self) -> (f64, f64) {
        self.most_common
    }

    /// Active target dimensions `(width, height)` in standard points, or `None` if Custom is invalid.
    pub(crate) fn target_size(&self) -> Option<(f64, f64)> {
        let (mc_w, mc_h) = self.most_common_size();
        let landscape = Orientation::of(mc_w, mc_h) == Orientation::Landscape;
        match self.target {
            TargetChoice::MostCommon => Some((mc_w, mc_h)),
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
            TargetChoice::Custom => {
                let w: f64 = self.custom_width.trim().parse().ok()?;
                let h: f64 = self.custom_height.trim().parse().ok()?;
                (w.is_finite()
                    && h.is_finite()
                    && w >= 1.0
                    && h >= 1.0
                    && w <= MAX_CUSTOM_PT
                    && h <= MAX_CUSTOM_PT)
                    .then_some((w, h))
            }
        }
    }

    fn reclassify_groups(&mut self) {
        let Some((tw, th)) = self.target_size() else {
            return;
        };
        for group in &mut self.groups {
            let (kind, action) =
                classify_group(group.width, group.height, group.has_viewport, tw, th);
            group.kind = kind;
            group.action = action;
        }
    }

    fn step_custom(&mut self, is_width: bool, delta: f64) {
        let field = if is_width {
            &mut self.custom_width
        } else {
            &mut self.custom_height
        };
        let current: f64 = field.trim().parse().unwrap_or(595.0);
        let next = (current + delta).clamp(1.0, MAX_CUSTOM_PT);
        *field = format_dim(next);
        self.reclassify_groups();
        self.error = None;
    }

    /// Builds the engine instructions for all groups set to `Resize`.
    pub(crate) fn build_instructions(&self) -> Option<Vec<EqualizePage>> {
        let (target_w, target_h) = self.target_size()?;
        let mut instructions = Vec::new();
        for group in &self.groups {
            if group.action != GroupAction::Resize || group.kind == GroupKind::MatchesTarget {
                continue;
            }
            for &page_index in &group.pages {
                instructions.push(EqualizePage {
                    page_index,
                    target_width: target_w,
                    target_height: target_h,
                });
            }
        }
        instructions.sort_by_key(|item| item.page_index);
        Some(instructions)
    }

    /// True when Apply should be enabled (valid target and at least one page to resize).
    pub(crate) fn can_apply(&self) -> bool {
        self.build_instructions()
            .is_some_and(|instructions| !instructions.is_empty())
    }

    /// The interactive row descriptors in order, used for keyboard navigation and diagnostics.
    pub(super) fn rows(&self) -> Vec<String> {
        if matches!(self.state, State::Running { .. }) {
            return vec!["cancel-run".into()];
        }
        let mut rows = vec!["target".to_owned()];
        if self.target == TargetChoice::Custom {
            rows.push("custom-width".into());
            rows.push("custom-height".into());
        }
        for (idx, group) in self.groups.iter().enumerate() {
            if group.kind != GroupKind::MatchesTarget {
                rows.push(format!("group:{idx}"));
            }
        }
        if self.can_apply() {
            rows.push("apply".into());
        }
        rows.push("close".into());
        rows
    }

    /// Group index to preview in the Before/After schematic (selected group if any, else first modified).
    fn preview_group_index(&self, selected_row: usize) -> Option<usize> {
        let rows = self.rows();
        if let Some(id) = rows.get(selected_row)
            && let Some(idx) = id
                .strip_prefix("group:")
                .and_then(|s| s.parse::<usize>().ok())
            && idx < self.groups.len()
        {
            return Some(idx);
        }
        self.groups
            .iter()
            .position(|g| g.action == GroupAction::Resize)
            .or_else(|| {
                self.groups
                    .iter()
                    .position(|g| g.kind != GroupKind::MatchesTarget)
            })
            .or((!self.groups.is_empty()).then_some(0))
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn target_label(target: TargetChoice, cx: &App) -> String {
    match target {
        TargetChoice::MostCommon => text(cx, "equalizeSizes.targetMostCommon"),
        TargetChoice::A4 => text(cx, "equalizeSizes.targetA4"),
        TargetChoice::Letter => text(cx, "equalizeSizes.targetLetter"),
        TargetChoice::Custom => text(cx, "equalizeSizes.targetCustom"),
    }
}

fn action_label(action: GroupAction, cx: &App) -> String {
    match action {
        GroupAction::Resize => text(cx, "equalizeSizes.actionResize"),
        GroupAction::Leave => text(cx, "equalizeSizes.actionLeave"),
    }
}

fn kind_description(group: &SizeGroup, target_w: f64, target_h: f64, cx: &App) -> String {
    let base = match group.kind {
        GroupKind::MatchesTarget => text(cx, "equalizeSizes.kindTarget"),
        GroupKind::SameShape => {
            let ratio = ((group.width / target_w) + (group.height / target_h)) * 0.5;
            let factor = format_scale_factor(group.width, group.height, target_w, target_h);
            let key = if ratio >= 1.0 {
                "equalizeSizes.kindLargerSameShape"
            } else {
                "equalizeSizes.kindSmallerSameShape"
            };
            text(cx, key).replace("{factor}", &factor)
        }
        GroupKind::SlightlyDifferent => text(cx, "equalizeSizes.kindSlightlyDifferent"),
        GroupKind::DifferentOrientation => text(cx, "equalizeSizes.kindDifferentOrientation"),
        GroupKind::DifferentShape => text(cx, "equalizeSizes.kindDifferentShape"),
        GroupKind::MeasurementViewport => text(cx, "equalizeSizes.kindViewport"),
    };
    if group.action == GroupAction::Resize
        && group
            .kind
            .adds_blank_margins(group.width, group.height, target_w, target_h)
    {
        format!("{base} · {}", text(cx, "equalizeSizes.blankMarginsHint"))
    } else {
        base
    }
}

impl Viewer {
    pub(super) fn equalize_open(
        &mut self,
        targets: Targets,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = EqualizeDialog::new(targets, self.pages(), self.viewport_pages());
        self.show_panel(Panel::Equalize(Box::new(dialog)), window, cx);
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

    fn equalize_dialog(&mut self) -> Option<(&mut usize, &mut EqualizeDialog)> {
        let Dialog {
            panel: Panel::Equalize(dialog),
            selected,
            ..
        } = self.controls.dialog.as_mut()?
        else {
            return None;
        };
        Some((selected, dialog))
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
        Some(
            ToastItem::new(format!("viewer-equalize-{tab_id}-{seq}"), tone, title)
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
                }),
        )
    }

    pub(super) fn record_equalize_outcome(&mut self, outcome: EqualizeOutcome) {
        self.controls.equalize_notice = Some(EqualizeNotice {
            seq: NOTICE_SEQ.fetch_add(1, Ordering::Relaxed),
            outcome,
        });
    }

    pub(super) fn equalize_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row_id = {
            let Some((selected, dialog)) = self.equalize_dialog() else {
                return;
            };
            let rows = dialog.rows();
            let Some(id) = rows.get(index).cloned() else {
                return;
            };
            *selected = index;
            id
        };
        match row_id.as_str() {
            "close" => self.dismiss(window, cx),
            "cancel-run" => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.stop();
                }
                cx.notify();
            }
            "target" => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.target = dialog.target.step(delta);
                    dialog.reclassify_groups();
                    dialog.error = None;
                }
                cx.notify();
            }
            "custom-width" => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.step_custom(true, delta as f64);
                }
                cx.notify();
            }
            "custom-height" => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.step_custom(false, delta as f64);
                }
                cx.notify();
            }
            "apply" => self.equalize_apply(window, cx),
            other => {
                if let Some(group_idx) = other
                    .strip_prefix("group:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    if let Some((_, dialog)) = self.equalize_dialog()
                        && let Some(group) = dialog.groups.get_mut(group_idx)
                        && group.kind != GroupKind::MatchesTarget
                    {
                        group.action = group.action.toggle();
                        dialog.error = None;
                    }
                    cx.notify();
                }
            }
        }
    }

    fn equalize_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (instructions, generation, total, doc_page_count) = {
            let Some((_, dialog)) = self.equalize_dialog() else {
                return;
            };
            if dialog.target_size().is_none() {
                dialog.error = Some(text(cx, "equalizeSizes.invalidTarget"));
                cx.notify();
                return;
            }
            let Some(instructions) = dialog.build_instructions() else {
                dialog.error = Some(text(cx, "equalizeSizes.nothingSelected"));
                cx.notify();
                return;
            };
            if instructions.is_empty() {
                dialog.error = Some(text(cx, "equalizeSizes.nothingSelected"));
                cx.notify();
                return;
            }
            let total = instructions.len() as u32;
            (
                instructions,
                dialog.targets.generation,
                total,
                dialog.sizes.len() as u32,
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
        let stop = Arc::new(AtomicBool::new(false));
        let progress_shared = Arc::new(std::sync::Mutex::new((0u32, total)));
        let progress_writer = progress_shared.clone();
        let started = shared.update(cx, |shared, cx| {
            shared.run_pages_cancellable(
                op,
                pages,
                generation,
                stop.clone(),
                move |completed, tot| {
                    if let Ok(mut guard) = progress_writer.lock() {
                        *guard = (completed, tot.max(1));
                    }
                },
                cx,
            )
        });
        let task = match started {
            Ok(task) => task,
            Err(error) => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.error = Some(error.message.clone());
                }
                self.page_op_failed("equalizeSizes", &error, cx);
                cx.notify();
                return;
            }
        };

        if let Some((selected, dialog)) = self.equalize_dialog() {
            dialog.state = State::Running {
                stop,
                completed: 0,
                total,
            };
            dialog.error = None;
            *selected = 0;
        }
        self.record(json!({
            "event": "page-operation",
            "operation": "equalizeSizes",
            "pages": touched.iter().map(|p| p + 1).collect::<Vec<_>>(),
        }));
        cx.notify();

        let id = self.document.as_ref().map(|doc| doc.id);
        let focus_after = self.controls.dialog.as_ref().map(|d| d.previous.clone());
        let window_handle = window.window_handle();

        // Poll engine progress onto the UI thread while the operation runs.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(40))
                    .await;
                let (completed, tot) = progress_shared.lock().map(|g| *g).unwrap_or((0, total));
                let keep_polling = this
                    .update(cx, |viewer, cx| {
                        let Some((_, dialog)) = viewer.equalize_dialog() else {
                            return false;
                        };
                        if let State::Running {
                            completed: c,
                            total: t,
                            ..
                        } = &mut dialog.state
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

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id && result.is_err() {
                    return;
                }
                match result {
                    Ok(Paged::Equalized { changed, outcome }) => {
                        viewer.controls.dialog = None;
                        if let Some(prev) = focus_after {
                            let _ = window_handle.update(cx, |_, window, cx| {
                                window.focus(&prev, cx);
                            });
                        }
                        viewer.editor.feedback_key("");
                        viewer.record_equalize_outcome(outcome);
                        viewer.record(json!({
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
                    Ok(Paged::Done) => {
                        viewer.controls.dialog = None;
                        if let Some(prev) = focus_after {
                            let _ = window_handle.update(cx, |_, window, cx| {
                                window.focus(&prev, cx);
                            });
                        }
                        viewer.editor.feedback_key("");
                        viewer.record_equalize_outcome(EqualizeOutcome {
                            resized: total,
                            skipped: doc_page_count.saturating_sub(total),
                            skipped_pattern: 0,
                        });
                        viewer.record(json!({
                            "event": "page-operation-done",
                            "operation": "equalizeSizes",
                        }));
                    }
                    Ok(Paged::Unchanged) => {
                        viewer.controls.dialog = None;
                        if let Some(prev) = focus_after {
                            let _ = window_handle.update(cx, |_, window, cx| {
                                window.focus(&prev, cx);
                            });
                        }
                        viewer.editor.feedback_key("");
                        viewer.record_equalize_outcome(EqualizeOutcome {
                            resized: 0,
                            skipped: doc_page_count,
                            skipped_pattern: 0,
                        });
                        viewer.record(json!({
                            "event": "page-operation-unchanged",
                            "operation": "equalizeSizes",
                        }));
                    }
                    Err(error) if error.code == "cancelled" => {
                        if let Some((_, dialog)) = viewer.equalize_dialog() {
                            dialog.state = State::Choosing;
                        }
                        viewer.record(json!({
                            "event": "page-operation-cancelled",
                            "operation": "equalizeSizes",
                        }));
                    }
                    Err(error) => {
                        if let Some((_, dialog)) = viewer.equalize_dialog() {
                            dialog.state = State::Choosing;
                            dialog.error = Some(error.message.clone());
                        }
                        viewer.page_op_failed("equalizeSizes", &error, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn equalize_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let (len, selected, is_running, is_custom_w, is_custom_h) = {
            let Some((sel, dialog)) = self.equalize_dialog() else {
                return false;
            };
            let rows = dialog.rows();
            let s = (*sel).min(rows.len().saturating_sub(1));
            *sel = s;
            let active = rows.get(s).map(String::as_str).unwrap_or("");
            let is_custom_w = active == "custom-width";
            let is_custom_h = active == "custom-height";
            (
                rows.len().max(1),
                s,
                matches!(dialog.state, State::Running { .. }),
                is_custom_w,
                is_custom_h,
            )
        };
        match key {
            "escape" => {
                if is_running {
                    if let Some((_, dialog)) = self.equalize_dialog() {
                        dialog.stop();
                    }
                } else {
                    self.dismiss(window, cx);
                }
            }
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                if let Some((sel, _)) = self.equalize_dialog() {
                    *sel = if back {
                        (selected + len - 1) % len
                    } else {
                        (selected + 1) % len
                    };
                }
            }
            "left" | "right" => {
                let delta = if key == "left" { -1 } else { 1 };
                let step = if m.shift { delta * 10 } else { delta };
                if is_custom_w || is_custom_h {
                    self.equalize_row(selected, step, window, cx);
                } else {
                    self.equalize_row(selected, delta, window, cx);
                }
            }
            "enter" | "space" if !event.is_held => {
                self.equalize_row(selected, 1, window, cx);
            }
            "backspace" if is_custom_w => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.custom_width.pop();
                    dialog.reclassify_groups();
                    dialog.error = None;
                }
            }
            "backspace" if is_custom_h => {
                if let Some((_, dialog)) = self.equalize_dialog() {
                    dialog.custom_height.pop();
                    dialog.reclassify_groups();
                    dialog.error = None;
                }
            }
            _ if (is_custom_w || is_custom_h) && !m.modified() => {
                let typed = event.keystroke.key_char.as_deref().unwrap_or_default();
                if !typed.is_empty()
                    && typed.chars().all(|c| c.is_ascii_digit() || c == '.')
                    && let Some((_, dialog)) = self.equalize_dialog()
                {
                    let field = if is_custom_w {
                        &mut dialog.custom_width
                    } else {
                        &mut dialog.custom_height
                    };
                    if field.len() < 8 && !(typed == "." && field.contains('.')) {
                        field.push_str(typed);
                        dialog.reclassify_groups();
                        dialog.error = None;
                    }
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn equalize_overlay(
        &self,
        dialog: &Dialog,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::Equalize(eq) = &dialog.panel else {
            return div().into_any_element();
        };
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let unit = text(cx, "crop.unitPoints");
        let title = text(cx, "equalizeSizes.dialogTitle");
        let view = cx.entity();

        // Running state: live progress bar + Cancel.
        if let State::Running {
            completed, total, ..
        } = &eq.state
        {
            let fraction = if *total > 0 {
                (*completed as f32 / *total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let label = text(cx, "equalizeSizes.progress")
                .replace("{completed}", &completed.to_string())
                .replace("{total}", &total.to_string());
            let cancel = {
                let view = view.clone();
                move |window: &mut Window, cx: &mut App| {
                    view.update(cx, |viewer, cx| viewer.equalize_row(0, 1, window, cx))
                }
            };
            return ui::Dialog::new(&dialog.focus, title)
                .width(460.)
                .keyboard(false)
                .selected(Some(0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_2()
                        .child(div().text_color(theme.text).child(label))
                        .child(
                            div()
                                .h(px(6.))
                                .w_full()
                                .rounded_full()
                                .bg(theme.border)
                                .overflow_hidden()
                                .child(
                                    div().h_full().w(gpui::relative(fraction)).bg(theme.primary),
                                ),
                        ),
                )
                .button(DialogButton::secondary(
                    text(cx, "common.cancel"),
                    cancel.clone(),
                ))
                .on_dismiss(text(cx, "common.cancel"), cancel)
                .on_bounds(move |bounds, cx| {
                    view.update(cx, |viewer, _| {
                        viewer.sidebar_bounds.insert("reader-dialog", bounds);
                    })
                })
                .into_any_element();
        }

        let rows = eq.rows();
        let (target_w, target_h) = eq.target_size().unwrap_or_else(|| eq.most_common_size());
        let apply_count = eq.build_instructions().map_or(0, |v| v.len());

        let mut body = div()
            .id("equalize-body")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_2();

        // Notice when all pages already share the same size (Req 2: keep target choice active).
        if eq.all_equal {
            let (mc_w, mc_h) = eq.most_common_size();
            let size_label = format_size(mc_w, mc_h, &unit);
            let notice = text(cx, "equalizeSizes.allEqual").replace("{size}", &size_label);
            body = body.child(
                div()
                    .id("equalize-all-equal")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .whitespace_normal()
                    .text_color(theme.muted)
                    .child(notice),
            );
        }

        // 1. Controls: Target and optional Custom W/H.
        let mut controls = div().flex().flex_col().gap_1();
        for (idx, row_id) in rows.iter().enumerate() {
            let selected = idx == dialog.selected;
            match row_id.as_str() {
                "target" => {
                    let val = format!(
                        "{} ({})",
                        target_label(eq.target, cx),
                        format_size(target_w, target_h, &unit)
                    );
                    controls = controls.child(self.equalize_control_row(
                        idx,
                        text(cx, "equalizeSizes.targetSize"),
                        val,
                        selected,
                        theme,
                        cx,
                    ));
                }
                "custom-width" => {
                    let val = format!("{} {unit}", eq.custom_width);
                    controls = controls.child(self.equalize_control_row(
                        idx,
                        text(cx, "equalizeSizes.customWidth"),
                        val,
                        selected,
                        theme,
                        cx,
                    ));
                }
                "custom-height" => {
                    let val = format!("{} {unit}", eq.custom_height);
                    controls = controls.child(self.equalize_control_row(
                        idx,
                        text(cx, "equalizeSizes.customHeight"),
                        val,
                        selected,
                        theme,
                        cx,
                    ));
                }
                _ => {}
            }
        }
        body = body.child(controls);

        // 2. Page size groups list.
        let mut group_list = div()
            .id("equalize-groups")
            .flex()
            .flex_col()
            .gap_1()
            .pt_1()
            .max_h(px(280.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme.border);

        for (group_idx, group) in eq.groups.iter().enumerate() {
            let count = group.pages.len();
            let count_text = if count == 1 {
                text(cx, "equalizeSizes.pageCountOne")
            } else {
                text(cx, "equalizeSizes.pageCountMany").replace("{count}", &count.to_string())
            };
            let header = format!(
                "{count_text} · {}",
                format_size(group.width, group.height, &unit)
            );
            let detail = kind_description(group, target_w, target_h, cx);
            let page_nums = if count > 0 && count < eq.sizes.len() {
                format!(
                    "{detail} · {}",
                    text(cx, "equalizeSizes.pagesPrefix")
                        .replace("{pages}", &format_page_list(&group.pages, 5))
                )
            } else {
                detail
            };

            let interactive_row = rows
                .iter()
                .position(|id| id == &format!("group:{group_idx}"));
            let is_selected = interactive_row == Some(dialog.selected);
            let badge = if group.kind == GroupKind::MatchesTarget {
                text(cx, "equalizeSizes.kindTarget")
            } else {
                action_label(group.action, cx)
            };

            let mut item = div()
                .id(("equalize-group", group_idx))
                .flex()
                .justify_between()
                .items_center()
                .gap_3()
                .px_2()
                .py_1()
                .rounded_md()
                .when(is_selected, |s| s.bg(theme.selected))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_sm().text_color(theme.text).child(header))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(page_nums),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .text_color(if group.action == GroupAction::Leave {
                            theme.muted
                        } else {
                            theme.primary
                        })
                        .child(badge),
                );

            if let Some(row_idx) = interactive_row {
                item = item
                    .role(Role::Button)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.hover))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.equalize_row(row_idx, 1, window, cx)
                    }));
            }
            group_list = group_list.child(item);
        }
        body = body.child(group_list);

        // 3. Before / After schematic preview for the active group.
        if let Some(preview_idx) = eq.preview_group_index(dialog.selected)
            && let Some(group) = eq.groups.get(preview_idx)
        {
            body = body.child(equalize_preview_card(
                group, target_w, target_h, &unit, theme, cx,
            ));
        }

        // 4. Summary or validation error.
        if !(eq.all_equal && apply_count == 0) {
            let summary = if apply_count == 1 {
                text(cx, "equalizeSizes.summaryOne")
            } else {
                text(cx, "equalizeSizes.summaryMany").replace("{count}", &apply_count.to_string())
            };
            body = body.child(div().text_xs().text_color(theme.muted).child(summary));
        }

        if let Some(err) = &eq.error {
            body = body.child(
                div()
                    .id("equalize-error")
                    .role(Role::Alert)
                    .text_xs()
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(err.clone()),
            );
        }

        let footer_selected = match rows.get(dialog.selected).map(String::as_str) {
            Some("apply") => Some(0),
            Some("close") => Some(1),
            _ => None,
        };
        let apply_action = {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |viewer, cx| {
                    if let Some(idx) = viewer.equalize_rows().iter().position(|r| r == "apply") {
                        viewer.equalize_row(idx, 1, window, cx);
                    }
                })
            }
        };
        let dismiss = {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };

        ui::Dialog::new(&dialog.focus, title)
            .description(text(cx, "equalizeSizes.dialogDescription"))
            .width(520.)
            .keyboard(false)
            .selected(footer_selected)
            .child(body)
            .button(
                DialogButton::primary(text(cx, "equalizeSizes.apply"), apply_action)
                    .disabled(apply_count == 0),
            )
            .button(DialogButton::secondary(
                text(cx, "common.cancel"),
                dismiss.clone(),
            ))
            .on_dismiss(text(cx, "common.close"), dismiss)
            .on_bounds(move |bounds, cx| {
                view.update(cx, |viewer, _| {
                    viewer.sidebar_bounds.insert("reader-dialog", bounds);
                })
            })
            .into_any_element()
    }

    fn equalize_control_row(
        &self,
        index: usize,
        label: String,
        value: String,
        selected: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(("equalize-row", index))
            .role(Role::Button)
            .aria_label(SharedString::from(format!("{label} {value}")))
            .aria_selected(selected)
            .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
            .flex()
            .justify_between()
            .items_center()
            .rounded_md()
            .px_2()
            .py_1p5()
            .gap_3()
            .cursor_pointer()
            .hover(move |s| s.bg(theme.hover))
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .child(div().text_sm().text_color(theme.text).child(label))
            .child(div().text_sm().text_color(theme.primary).child(value))
            .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                viewer.equalize_row(index, 1, window, cx)
            }))
            .into_any_element()
    }
}

/// Schematic Before / After preview box for one page size group.
fn equalize_preview_card(
    group: &SizeGroup,
    target_w: f64,
    target_h: f64,
    unit: &str,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    const BOX_MAX: f32 = 56.0;
    let fit_box = |w: f64, h: f64| -> (f32, f32) {
        let max_side = w.max(h).max(1.0);
        let s = BOX_MAX as f64 / max_side;
        ((w * s).max(12.0) as f32, (h * s).max(12.0) as f32)
    };
    let (before_w, before_h) = fit_box(group.width, group.height);
    let (after_w, after_h) = match group.action {
        GroupAction::Leave => (before_w, before_h),
        GroupAction::Resize => fit_box(target_w, target_h),
    };
    // Inner content footprint inside the After frame (exact uniform scale, centred).
    let (inner_w, inner_h) = match group.action {
        GroupAction::Leave => (after_w, after_h),
        GroupAction::Resize => {
            let s = (target_w / group.width.max(1.0)).min(target_h / group.height.max(1.0));
            let frac_w = ((group.width * s) / target_w.max(1.0)).clamp(0.1, 1.0) as f32;
            let frac_h = ((group.height * s) / target_h.max(1.0)).clamp(0.1, 1.0) as f32;
            (after_w * frac_w, after_h * frac_h)
        }
    };
    let after_dims = match group.action {
        GroupAction::Leave => format_size(group.width, group.height, unit),
        GroupAction::Resize => format_size(target_w, target_h, unit),
    };

    div()
        .id("equalize-preview")
        .flex()
        .items_center()
        .justify_around()
        .gap_3()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted)
                        .child(text(cx, "equalizeSizes.previewBefore")),
                )
                .child(
                    div()
                        .w(px(before_w))
                        .h(px(before_h))
                        .border_1()
                        .border_color(theme.muted)
                        .bg(theme.selected),
                )
                .child(div().text_xs().text_color(theme.muted).child(format_size(
                    group.width,
                    group.height,
                    unit,
                ))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_0p5()
                .child(div().text_sm().text_color(theme.muted).child("→"))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.primary)
                        .child(action_label(group.action, cx)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted)
                        .child(text(cx, "equalizeSizes.previewAfter")),
                )
                .child(
                    div()
                        .w(px(after_w))
                        .h(px(after_h))
                        .border_1()
                        .border_color(theme.primary)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().w(px(inner_w)).h(px(inner_h)).bg(theme.selected)),
                )
                .child(div().text_xs().text_color(theme.text).child(after_dims)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(w: f64, h: f64, rotation: u16, user_unit: f64) -> PageBox {
        PageBox {
            view_box: [0.0, 0.0, w, h],
            rotation,
            user_unit,
        }
    }

    #[test]
    fn groups_classifies_vp_and_merges_resize_actions() {
        // 10 ordinary A4 pages, 2 wrong-DPI 8x A4 pages, 1 narrow-tall scan,
        // 1 landscape foldout, and 1 wrong-DPI page with /VP measurement viewport.
        let mut pages = vec![page(595.0, 842.0, 0, 1.0); 10];
        pages.push(page(4760.0, 6736.0, 0, 1.0));
        pages.push(page(4760.5, 6735.8, 0, 1.0)); // within ±1 pt -> same group
        pages.push(page(500.0, 842.0, 0, 1.0)); // aspect ratio ~1.19x -> SlightlyDifferent / Resize
        pages.push(page(1190.0, 842.0, 0, 1.0)); // landscape -> DifferentOrientation / Leave
        pages.push(page(4760.0, 6736.0, 0, 1.0)); // index 14: has /VP -> MeasurementViewport / Leave

        let targets = Targets {
            pages: vec![0],
            generation: 1,
        };
        let dialog = EqualizeDialog::new(targets, &pages, &[14]);
        assert!(!dialog.all_equal);
        assert_eq!(dialog.groups.len(), 5);

        // Most common group (10 A4 pages) -> MatchesTarget / Leave.
        assert_eq!(dialog.groups[0].pages.len(), 10);
        assert_eq!(dialog.groups[0].kind, GroupKind::MatchesTarget);
        assert_eq!(dialog.groups[0].action, GroupAction::Leave);

        // 2 wrong-DPI 8x pages -> SameShape / Resize (no blank margins).
        let wrong_dpi = dialog
            .groups
            .iter()
            .find(|g| g.pages == vec![10, 11])
            .unwrap();
        assert_eq!(wrong_dpi.kind, GroupKind::SameShape);
        assert_eq!(wrong_dpi.action, GroupAction::Resize);
        assert!(!wrong_dpi.kind.adds_blank_margins(
            wrong_dpi.width,
            wrong_dpi.height,
            595.0,
            842.0
        ));

        // Narrow-tall page -> SlightlyDifferent / Resize (adds blank margins).
        let narrow = dialog.groups.iter().find(|g| g.pages == vec![12]).unwrap();
        assert_eq!(narrow.kind, GroupKind::SlightlyDifferent);
        assert_eq!(narrow.action, GroupAction::Resize);
        assert!(
            narrow
                .kind
                .adds_blank_margins(narrow.width, narrow.height, 595.0, 842.0)
        );

        // Landscape foldout -> DifferentOrientation / Leave.
        let foldout = dialog.groups.iter().find(|g| g.pages == vec![13]).unwrap();
        assert_eq!(foldout.kind, GroupKind::DifferentOrientation);
        assert_eq!(foldout.action, GroupAction::Leave);

        // /VP measurement viewport page -> separate group, defaults to Leave!
        let vp_group = dialog.groups.iter().find(|g| g.pages == vec![14]).unwrap();
        assert!(vp_group.has_viewport);
        assert_eq!(vp_group.kind, GroupKind::MeasurementViewport);
        assert_eq!(vp_group.action, GroupAction::Leave);

        // Build instructions includes pages 10, 11, 12, skipping 0..10, 13 (foldout), and 14 (/VP).
        let instructions = dialog.build_instructions().unwrap();
        assert_eq!(
            instructions
                .iter()
                .map(|i| i.page_index)
                .collect::<Vec<_>>(),
            vec![10, 11, 12]
        );
        // No page-range or scope row exists in v1 (Req 3).
        assert!(!dialog.rows().iter().any(|r| r == "scope"));
    }

    #[test]
    fn all_equal_letter_keeps_target_choice_and_enables_apply_for_a4() {
        // Two equal US Letter pages (second rotated 90° with UserUnit 2 -> same 612 x 792).
        let pages = vec![page(612.0, 792.0, 0, 1.0), page(396.0, 306.0, 90, 2.0)];
        let mut dialog = EqualizeDialog::new(
            Targets {
                pages: vec![0],
                generation: 0,
            },
            &pages,
            &[],
        );
        assert!(dialog.all_equal);
        // At default Most Common target, Apply is disabled (not in rows), target choice stays present.
        assert!(!dialog.can_apply());
        assert_eq!(dialog.rows(), vec!["target", "close"]);

        // Switching target to A4 enables Apply for all Letter pages!
        dialog.target = TargetChoice::A4;
        dialog.reclassify_groups();
        assert!(dialog.can_apply());
        assert_eq!(dialog.build_instructions().unwrap().len(), 2);
        assert!(dialog.rows().iter().any(|r| r == "apply"));
    }

    #[test]
    fn most_common_excludes_viewport_pages_and_breaks_ties_by_first_appearance() {
        // Two A4 ordinary pages vs one 8x ordinary + one 8x /VP page -> A4 must win!
        let pages = vec![
            page(595.0, 842.0, 0, 1.0),
            page(595.0, 842.0, 0, 1.0),
            page(4760.0, 6736.0, 0, 1.0),
            page(4760.0, 6736.0, 0, 1.0), // /VP
        ];
        let dialog = EqualizeDialog::new(
            Targets {
                pages: vec![0],
                generation: 0,
            },
            &pages,
            &[3],
        );
        assert_eq!(dialog.most_common_size(), (595.0, 842.0));
        // Equal-count ordinary tie picks the earliest appearing size (612x792).
        let tied = vec![page(612.0, 792.0, 0, 1.0), page(595.0, 842.0, 0, 1.0)];
        let tied_dialog = EqualizeDialog::new(
            Targets {
                pages: vec![0],
                generation: 0,
            },
            &tied,
            &[],
        );
        assert_eq!(tied_dialog.most_common_size(), (612.0, 792.0));
    }

    #[test]
    fn formats_compact_page_lists_and_custom_targets() {
        assert_eq!(format_page_list(&[0, 1, 2, 5, 9, 10], 5), "1-3, 6, 10-11");
        assert_eq!(format_page_list(&[0, 2, 4, 6, 8, 10], 3), "1, 3, 5, …");

        let pages = vec![page(612.0, 792.0, 0, 1.0), page(595.28, 841.89, 0, 1.0)];
        let mut dialog = EqualizeDialog::new(
            Targets {
                pages: vec![0],
                generation: 0,
            },
            &pages,
            &[],
        );
        dialog.target = TargetChoice::Custom;
        dialog.custom_width = "0".into();
        assert_eq!(dialog.target_size(), None);
        assert!(!dialog.can_apply());
        dialog.custom_width = "500".into();
        dialog.custom_height = "700".into();
        dialog.reclassify_groups();
        assert_eq!(dialog.target_size(), Some((500.0, 700.0)));
        assert!(dialog.can_apply());
    }

    #[gpui::test]
    fn completion_toast_reports_resized_skipped_and_pattern_counts(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.record_equalize_outcome(EqualizeOutcome {
                resized: 3,
                skipped: 7,
                skipped_pattern: 0,
            });
            let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            let toast = toasts
                .iter()
                .find(|t| t.id.starts_with("viewer-equalize-tab-1-"))
                .expect("equalize success toast");
            assert_eq!(toast.tone, ToastTone::Success);
            let desc = toast.description.as_deref().unwrap_or("");
            assert!(desc.contains('3') && desc.contains('7'), "desc: {desc}");

            // Inherited form-pattern skip escalates tone to Warning and explains why.
            viewer.record_equalize_outcome(EqualizeOutcome {
                resized: 2,
                skipped: 5,
                skipped_pattern: 1,
            });
            let toasts2 = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            let warn = toasts2
                .iter()
                .find(|t| t.id.starts_with("viewer-equalize-tab-1-"))
                .expect("equalize warning toast");
            assert_eq!(warn.tone, ToastTone::Warning);
            let desc2 = warn.description.as_deref().unwrap_or("");
            assert!(
                desc2.contains('2') && desc2.contains('5') && desc2.contains('1'),
                "warn desc: {desc2}"
            );
        });
    }
}
