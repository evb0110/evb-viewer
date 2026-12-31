//! Draw a crop on the visible page, then review margins (`pt`, `mm`, `in`) with a live
//! page preview, page scope selection, and Apply / Remove Crop actions matching Stable's
//! `PdfCropDialog.vue` and `PdfPageScopeRadioGroup.vue`.
mod selection;

use self::selection::{Geometry, NormalizedRect, Stage};
use super::{Dialog, Panel, Targets, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    field::{self, Field},
    layout::PageBox,
    page_range,
    pilot_edit::{Margins, PageOp},
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui::{
        self, DialogButton, Kept, NumberChanged, NumberCommitted, NumberField, NumberFieldConfig,
        tokens,
    },
    viewport::unit::Unit,
};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    KeyDownEvent, MouseButton, Pixels, Role, SharedString, Subscription, Window, canvas, div, fill,
    point, prelude::*, px, relative, rgba, size,
};

const MARGIN_KEYS: [&str; 4] = [
    "crop.marginTop",
    "crop.marginBottom",
    "crop.marginLeft",
    "crop.marginRight",
];

const MARGIN_IDS: [&str; 4] = [
    "crop-margin-top",
    "crop-margin-bottom",
    "crop-margin-left",
    "crop-margin-right",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Current,
    Even,
    Odd,
    Selected,
    Range,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusStop {
    Margin(usize),
    Unit,
    Scope(Scope),
    Range,
    Mirror,
    Remove,
    Cancel,
    Apply,
}

struct CropEditFields {
    margins: [Entity<NumberField>; 4],
    range: Entity<Field>,
    mirror: FocusHandle,
    opposite: Kept<usize, Option<Geometry>>,
    _subs: Vec<Subscription>,
}

pub(in crate::viewport) struct CropDialog {
    stage: Stage,
    /// Top, bottom, left, right margins stored in physical PDF points.
    margins_pt: [f64; 4],
    /// Active display unit (`pt`, `mm`, `in`); margins remain stored in physical points.
    unit: Unit,
    /// Full page geometry for the drawn page (`mediaBox`, `cropBox`, `rotation`, `userUnit`).
    geometry: Option<Box<Geometry>>,
    /// Background read of full page geometry when finishing the selection drag.
    geometry_read: Kept<(usize, u64), ()>,
    /// The command's revision and original selection stay fixed while the dialog is open.
    targets: Targets,
    scope: Scope,
    mirror_even_odd: bool,
    /// True when checking Mirror automatically switched `Scope::Current` to `Scope::All`,
    /// so immediately unchecking Mirror restores `Scope::Current`.
    auto_switched_from_current: bool,
    range: String,
    range_touched: bool,
    current: usize,
    count: usize,
    error: bool,
    fields: Option<Box<CropEditFields>>,
}

fn margin_field_config(unit: Unit) -> NumberFieldConfig {
    NumberFieldConfig {
        min: Some(0.0),
        max: None,
        step: unit.step(),
        precision: Some(unit.max_fraction_digits()),
        allow_empty: false,
    }
}

impl CropDialog {
    /// `targets` holds only the pages the reader named; with none, the crop is for the page it is
    /// drawn on.
    pub(in crate::viewport) fn new(targets: Targets, current: usize, pages: &[PageBox]) -> Self {
        let current = match targets.pages.as_slice() {
            [page] => *page as usize + 1,
            _ => current.max(1),
        };
        let geometry = pages
            .get(current.saturating_sub(1))
            .map(|page| Box::new(Geometry::from_page_box(page)));
        let mut crop = Self {
            stage: Stage::start(),
            margins_pt: [0.0; 4],
            unit: Unit::Pt,
            geometry,
            geometry_read: Kept::new(),
            targets,
            scope: Scope::Current,
            mirror_even_odd: false,
            auto_switched_from_current: false,
            range: String::new(),
            range_touched: false,
            current,
            count: pages.len(),
            error: false,
            fields: None,
        };
        crop.scope = crop.first_scope();
        crop
    }

    /// The pages the reader named stay the pages to crop, whichever page the crop is drawn on.
    fn first_scope(&self) -> Scope {
        if self.has_selected_scope() {
            Scope::Selected
        } else {
            Scope::Current
        }
    }

    fn has_selected_scope(&self) -> bool {
        !self.targets.pages.is_empty()
            && self.targets.pages != [self.current.saturating_sub(1) as u32]
    }

    /// Scope options in Stable's exact `PdfCropDialog.vue` order:
    /// `All`, `Current`, `Even`, `Odd`, optional `Selected`, and `Range` last.
    fn scope_choices(&self) -> Vec<Scope> {
        let mut choices = vec![Scope::All, Scope::Current, Scope::Even, Scope::Odd];
        if self.has_selected_scope() {
            choices.push(Scope::Selected);
        }
        choices.push(Scope::Range);
        choices
    }

    fn scope_supports_mirror(&self, scope: Scope) -> bool {
        if self.count < 2 {
            return false;
        }
        match scope {
            Scope::All => true,
            Scope::Selected => self
                .targets
                .pages
                .windows(2)
                .any(|pair| pair[0] % 2 != pair[1] % 2),
            Scope::Range => page_range::span(&self.range, self.count as u32)
                .is_some_and(|(first, last)| last > first),
            Scope::Current | Scope::Even | Scope::Odd => false,
        }
    }

    /// Enabled whenever mirroring applies to the active scope, or on `Current` in a multi-page PDF
    /// where checking it switches scope to `All` in one click.
    fn can_toggle_mirror(&self) -> bool {
        self.count >= 2 && (self.scope == Scope::Current || self.scope_supports_mirror(self.scope))
    }

    fn mirror_effective(&self) -> bool {
        self.mirror_even_odd && self.scope_supports_mirror(self.scope)
    }

    fn sync_mirror_to_scope(&mut self) {
        if !self.scope_supports_mirror(self.scope) {
            self.mirror_even_odd = false;
        }
    }

    fn focus_stops(&self) -> Vec<FocusStop> {
        let mut stops = vec![
            FocusStop::Margin(0),
            FocusStop::Margin(1),
            FocusStop::Margin(2),
            FocusStop::Margin(3),
            FocusStop::Unit,
        ];
        for scope in self.scope_choices() {
            stops.push(FocusStop::Scope(scope));
        }
        if self.scope == Scope::Range {
            stops.push(FocusStop::Range);
        }
        if self.can_toggle_mirror() {
            stops.push(FocusStop::Mirror);
        }
        stops.extend([FocusStop::Remove, FocusStop::Cancel, FocusStop::Apply]);
        stops
    }

    fn pages(&self) -> Vec<u32> {
        let total = self.count as u32;
        if total == 0 {
            return Vec::new();
        }
        match self.scope {
            Scope::Selected => self.targets.pages.clone(),
            Scope::Current => vec![self.current.clamp(1, total as usize) as u32 - 1],
            Scope::All => (0..total).collect(),
            Scope::Even => (1..total).step_by(2).collect(),
            Scope::Odd => (0..total).step_by(2).collect(),
            Scope::Range => page_range::span(&self.range, total)
                .map(|(first, last)| (first - 1..last).collect())
                .unwrap_or_default(),
        }
    }

    fn value(&self, side: usize) -> f64 {
        self.margins_pt[side]
    }

    /// The margins, when the drawn page keeps part of its full MediaBox visible
    /// (matching Stable `PdfCropDialog.vue:363-368`; the engine preflights every
    /// other selected page's true MediaBox on Apply so an already-cropped sibling
    /// page never blocks valid margins).
    fn margins(&self) -> Option<Margins> {
        let margins = Margins {
            top: self.value(0),
            bottom: self.value(1),
            left: self.value(2),
            right: self.value(3),
        };
        let geometry = self.geometry.as_ref()?;
        let unit = if geometry.user_unit > 0.0 {
            geometry.user_unit
        } else {
            1.0
        };
        let w = geometry.media_box.width * unit;
        let h = geometry.media_box.height * unit;
        let fits = margins.left + margins.right < w && margins.top + margins.bottom < h;
        (margins.valid() && fits).then_some(margins)
    }

    fn range_invalid(&self) -> bool {
        self.scope == Scope::Range
            && (self.range_touched || !self.range.trim().is_empty())
            && self.pages().is_empty()
    }

    fn scope_option_label(&self, scope: Scope, strings: &Strings) -> String {
        match scope {
            Scope::All => strings
                .text("crop.scopeAll")
                .replace("{count}", &strings.format_uint(self.count as u64)),
            Scope::Current => strings
                .text("crop.scopeCurrent")
                .replace("{page}", &strings.format_uint(self.current as u64)),
            Scope::Even => strings.text("crop.scopeEven").to_owned(),
            Scope::Odd => strings.text("crop.scopeOdd").to_owned(),
            Scope::Selected if !self.has_selected_scope() => strings
                .text("crop.scopeSelected")
                .replace("{count}", &strings.format_uint(0)),
            Scope::Selected => match self.targets.pages.as_slice() {
                [page] => strings
                    .text("crop.scopeSelectedPage")
                    .replace("{page}", &strings.format_uint(u64::from(*page) + 1)),
                pages => strings
                    .text("crop.scopeSelected")
                    .replace("{count}", &strings.format_uint(pages.len() as u64)),
            },
            Scope::Range => strings.text("crop.scopeRange").to_owned(),
        }
    }

    #[cfg(test)]
    fn step_points(&mut self, side: usize, by: f64) {
        self.margins_pt[side] = (self.margins_pt[side] + by).max(0.0);
        self.error = false;
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Paints a crisp 1 px dashed border around `bounds` for the existing `cropBox` preview.
fn paint_dashed_rect(window: &mut Window, bounds: Bounds<Pixels>, stroke: Pixels, color: Hsla) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let t = f32::from(stroke).max(1.0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let dash = 4.0_f32;
    let gap = 3.0_f32;
    let mut x = 0.0_f32;
    while x < w {
        let len = (w - x).min(dash);
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(x), bounds.top()),
                size(px(len), px(t)),
            ),
            color,
        ));
        if h > t {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left() + px(x), bounds.bottom() - px(t)),
                    size(px(len), px(t)),
                ),
                color,
            ));
        }
        x += dash + gap;
    }
    let mut y = 0.0_f32;
    while y < h {
        let len = (h - y).min(dash);
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left(), bounds.top() + px(y)),
                size(px(t), px(len)),
            ),
            color,
        ));
        if w > t {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.right() - px(t), bounds.top() + px(y)),
                    size(px(t), px(len)),
                ),
                color,
            ));
        }
        y += dash + gap;
    }
}

impl Viewer {
    /// The open crop dialog and its selected stop index.
    fn crop_dialog(&mut self) -> Option<(&mut usize, &mut CropDialog)> {
        let Dialog {
            panel: Panel::Crop(crop),
            selected,
            ..
        } = self.controls.dialog.as_mut()?
        else {
            return None;
        };
        Some((selected, crop))
    }

    fn build_margin_fields(
        unit: Unit,
        margins_pt: [f64; 4],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ([Entity<NumberField>; 4], Vec<Subscription>) {
        let config = margin_field_config(unit);
        let labels: [String; 4] = MARGIN_KEYS.map(|key| text(cx, key));
        let mut subs = Vec::with_capacity(12);
        let fields = std::array::from_fn(|side| {
            let initial = unit.points_to_unit(margins_pt[side]);
            let nf = NumberField::new(config, Some(initial), labels[side].clone(), cx);
            let focus_handle = nf.focus_handle(cx);
            subs.push(cx.on_focus(&focus_handle, window, move |viewer, _, cx| {
                if let Some((selected, crop)) = viewer.crop_dialog() {
                    let stops = crop.focus_stops();
                    if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Margin(side)) {
                        *selected = idx;
                    }
                    cx.notify();
                }
            }));
            subs.push(
                cx.subscribe(&nf, move |viewer, _, event: &NumberChanged, cx| {
                    if let Some(val) = event.0
                        && val.is_finite()
                        && val >= 0.0
                        && let Some((_, crop)) = viewer.crop_dialog()
                    {
                        crop.margins_pt[side] = crop.unit.unit_to_points(val);
                        crop.error = false;
                        cx.notify();
                    }
                }),
            );
            subs.push(
                cx.subscribe(&nf, move |viewer, _, _: &NumberCommitted, cx| {
                    if let Some((_, crop)) = viewer.crop_dialog() {
                        crop.error = false;
                        cx.notify();
                    }
                }),
            );
            nf
        });
        (fields, subs)
    }

    fn init_crop_edit_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, crop)) = self.crop_dialog() else {
            return;
        };
        let unit = crop.unit;
        let margins_pt = crop.margins_pt;
        let initial_range = crop.range.clone();
        let (margins, margin_subs) = Self::build_margin_fields(unit, margins_pt, window, cx);
        let range_label = text(cx, "crop.scopeRange");
        let range = cx.new(|cx| Field::inline_search(&initial_range, range_label, cx));
        let range_focus_handle = range.focus_handle(cx);
        let range_focus = cx.on_focus(&range_focus_handle, window, |viewer, _, cx| {
            if let Some((selected, crop)) = viewer.crop_dialog() {
                crop.scope = Scope::Range;
                crop.auto_switched_from_current = false;
                crop.sync_mirror_to_scope();
                crop.error = false;
                let stops = crop.focus_stops();
                if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Range) {
                    *selected = idx;
                }
                cx.notify();
            }
        });
        let range_blur = cx.on_blur(&range_focus_handle, window, |viewer, _, cx| {
            if let Some((_, crop)) = viewer.crop_dialog()
                && crop.scope == Scope::Range
            {
                crop.range_touched = true;
                cx.notify();
            }
        });
        let range_observe = cx.observe(&range, |viewer, field, cx| {
            let next = field.read(cx).text().to_owned();
            if let Some((_, crop)) = viewer.crop_dialog()
                && crop.range != next
            {
                crop.range = next;
                crop.sync_mirror_to_scope();
                crop.error = false;
                cx.notify();
            }
        });
        let mirror = cx.focus_handle();
        let mirror_focus = cx.on_focus(&mirror, window, |viewer, _, cx| {
            if let Some((selected, crop)) = viewer.crop_dialog() {
                let stops = crop.focus_stops();
                if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Mirror) {
                    *selected = idx;
                }
                cx.notify();
            }
        });
        let mut subs = margin_subs;
        subs.extend([range_focus, range_blur, range_observe, mirror_focus]);
        if let Some((_, crop)) = self.crop_dialog() {
            crop.fields = Some(Box::new(CropEditFields {
                margins,
                range,
                mirror,
                opposite: Kept::new(),
                _subs: subs,
            }));
        }
    }

    /// Transitions the open Crop dialog from drag selection into the review dialog.
    fn enter_crop_edit(
        &mut self,
        page: usize,
        geometry: Geometry,
        margins_pt: [f64; 4],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, crop)) = self.crop_dialog() else {
            return;
        };
        crop.current = page;
        crop.scope = crop.first_scope();
        crop.geometry = Some(Box::new(geometry));
        crop.margins_pt = margins_pt;
        crop.mirror_even_odd = false;
        crop.auto_switched_from_current = false;
        crop.range_touched = false;
        crop.error = false;
        crop.stage = Stage::Edit;
        *selected = 0;
        self.init_crop_edit_fields(window, cx);
    }

    fn set_crop_unit(&mut self, next_unit: Unit, window: &mut Window, cx: &mut Context<Self>) {
        let Some((selected, crop)) = self.crop_dialog() else {
            return;
        };
        if crop.unit == next_unit {
            return;
        }
        crop.unit = next_unit;
        let margins_pt = crop.margins_pt;
        let margin_entities = crop.fields.as_ref().map(|f| f.margins.clone());
        let stops = crop.focus_stops();
        if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Unit) {
            *selected = idx;
        }
        if let Some(margin_entities) = margin_entities {
            let config = margin_field_config(next_unit);
            for (side, nf) in margin_entities.into_iter().enumerate() {
                let converted = next_unit.points_to_unit(margins_pt[side]);
                nf.update(cx, |field, cx| {
                    field.set_config(config, Some(window), cx);
                    field.set_value(Some(converted), Some(window), cx);
                });
            }
        }
        cx.notify();
    }

    fn step_crop_margin(
        &mut self,
        side: usize,
        display_delta: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, crop)) = self.crop_dialog() else {
            return;
        };
        let next_display =
            (crop.unit.points_to_unit(crop.margins_pt[side]) + display_delta).max(0.0);
        crop.margins_pt[side] = crop.unit.unit_to_points(next_display);
        crop.error = false;
        let nf = crop.fields.as_ref().map(|f| f.margins[side].clone());
        if let Some(nf) = nf {
            nf.update(cx, |field, cx| {
                field.set_value(Some(next_display), Some(window), cx);
            });
        }
        cx.notify();
    }

    fn select_crop_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Crop(crop),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        crop.scope = scope;
        crop.auto_switched_from_current = false;
        crop.sync_mirror_to_scope();
        crop.error = false;
        let stops = crop.focus_stops();
        if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Scope(scope)) {
            *selected = idx;
        }
        let focus_target = if scope == Scope::Range {
            crop.fields
                .as_ref()
                .map(|f| f.range.focus_handle(cx))
                .unwrap_or_else(|| focus.clone())
        } else {
            focus.clone()
        };
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn set_crop_mirror(&mut self, checked: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Crop(crop),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        if !crop.can_toggle_mirror() {
            return;
        }
        if checked {
            if crop.scope == Scope::Current {
                crop.scope = Scope::All;
                crop.auto_switched_from_current = true;
            }
            crop.mirror_even_odd = crop.scope_supports_mirror(crop.scope);
        } else {
            crop.mirror_even_odd = false;
            if crop.auto_switched_from_current && crop.scope == Scope::All {
                crop.scope = Scope::Current;
            }
            crop.auto_switched_from_current = false;
        }
        crop.error = false;
        let stops = crop.focus_stops();
        if let Some(idx) = stops.iter().position(|s| *s == FocusStop::Mirror) {
            *selected = idx;
        }
        let focus_target = crop
            .fields
            .as_ref()
            .map(|f| f.mirror.clone())
            .unwrap_or_else(|| focus.clone());
        window.focus(&focus_target, cx);
        cx.notify();
    }

    fn focus_crop_stop(&mut self, stop: FocusStop, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Crop(crop),
            focus,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        if stop == FocusStop::Range {
            crop.scope = Scope::Range;
            crop.auto_switched_from_current = false;
            crop.sync_mirror_to_scope();
            crop.error = false;
        }
        let handle = match stop {
            FocusStop::Margin(side) => crop
                .fields
                .as_ref()
                .map(|f| f.margins[side].focus_handle(cx))
                .unwrap_or_else(|| focus.clone()),
            FocusStop::Range => crop
                .fields
                .as_ref()
                .map(|f| f.range.focus_handle(cx))
                .unwrap_or_else(|| focus.clone()),
            FocusStop::Mirror => crop
                .fields
                .as_ref()
                .map(|f| f.mirror.clone())
                .unwrap_or_else(|| focus.clone()),
            FocusStop::Unit
            | FocusStop::Scope(_)
            | FocusStop::Remove
            | FocusStop::Cancel
            | FocusStop::Apply => focus.clone(),
        };
        window.focus(&handle, cx);
    }

    fn crop_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, crop)) = self.crop_dialog() else {
            return;
        };
        let pages = crop.pages();
        let generation = crop.targets.generation;
        if pages.is_empty() {
            if crop.scope == Scope::Range {
                crop.range_touched = true;
            }
            crop.error = true;
            cx.notify();
            return;
        }
        let Some(margins) = crop.margins() else {
            crop.error = true;
            cx.notify();
            return;
        };
        let mirror_from = crop.mirror_effective().then_some(crop.current as u32 - 1);
        self.dismiss(window, cx);
        self.run_page_op(
            PageOp::Crop {
                pages,
                margins,
                mirror_from,
            },
            generation,
            cx,
        );
    }

    fn crop_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, crop)) = self.crop_dialog() else {
            return;
        };
        let pages = crop.pages();
        let generation = crop.targets.generation;
        if pages.is_empty() {
            if crop.scope == Scope::Range {
                crop.range_touched = true;
            }
            crop.error = true;
            cx.notify();
            return;
        }
        self.dismiss(window, cx);
        self.run_page_op(PageOp::RemoveCrop { pages }, generation, cx);
    }

    /// Enter, Space or a programmatic activation on stop `index`.
    pub(super) fn crop_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stop = {
            let Some((selected, crop)) = self.crop_dialog() else {
                return;
            };
            let stops = crop.focus_stops();
            let Some(stop) = stops.get(index).copied() else {
                return;
            };
            *selected = index;
            stop
        };
        match stop {
            FocusStop::Margin(side) => {
                let step = self
                    .crop_dialog()
                    .map(|(_, crop)| crop.unit.step())
                    .unwrap_or(1.0);
                self.step_crop_margin(side, delta as f64 * step, window, cx);
            }
            FocusStop::Unit => {
                let next_unit = self.crop_dialog().map(|(_, crop)| {
                    let idx = Unit::ALL.iter().position(|u| *u == crop.unit).unwrap_or(0);
                    Unit::ALL[(idx as isize + delta).rem_euclid(Unit::ALL.len() as isize) as usize]
                });
                if let Some(unit) = next_unit {
                    self.set_crop_unit(unit, window, cx);
                }
            }
            FocusStop::Scope(scope) => self.select_crop_scope(scope, window, cx),
            FocusStop::Range => self.select_crop_scope(Scope::Range, window, cx),
            FocusStop::Mirror => {
                if let Some(next) = self.crop_dialog().map(|(_, crop)| !crop.mirror_effective()) {
                    self.set_crop_mirror(next, window, cx);
                }
            }
            FocusStop::Remove => self.crop_remove(window, cx),
            FocusStop::Cancel => self.dismiss(window, cx),
            FocusStop::Apply => self.crop_apply(window, cx),
        }
    }

    pub(super) fn crop_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some((row, crop)) = self.crop_dialog() else {
            return false;
        };
        if !matches!(crop.stage, Stage::Edit) {
            self.crop_selection_key(event, window, cx);
            return true;
        }
        let focused_margin = crop.fields.as_ref().and_then(|fields| {
            fields
                .margins
                .iter()
                .position(|nf| nf.focus_handle(cx).is_focused(window))
        });
        let in_range = crop
            .fields
            .as_ref()
            .is_some_and(|fields| fields.range.focus_handle(cx).is_focused(window));
        let in_mirror = crop
            .fields
            .as_ref()
            .is_some_and(|fields| fields.mirror.is_focused(window));
        let in_field = focused_margin.is_some() || in_range;
        let composing = if let Some(side) = focused_margin {
            crop.fields
                .as_ref()
                .is_some_and(|f| f.margins[side].read(cx).field().read(cx).is_composing())
        } else if in_range {
            crop.fields
                .as_ref()
                .is_some_and(|f| f.range.read(cx).is_composing())
        } else {
            false
        };
        if composing {
            return false;
        }
        let stops = crop.focus_stops();
        let len = stops.len();
        let current_idx = if let Some(side) = focused_margin {
            stops
                .iter()
                .position(|s| *s == FocusStop::Margin(side))
                .unwrap_or(0)
        } else if in_range {
            stops
                .iter()
                .position(|s| *s == FocusStop::Range)
                .unwrap_or(0)
        } else if in_mirror {
            stops
                .iter()
                .position(|s| *s == FocusStop::Mirror)
                .unwrap_or(0)
        } else {
            (*row).min(len.saturating_sub(1))
        };
        let current_stop = stops[current_idx];

        match key {
            "escape" if !m.modified() => {
                self.dismiss(window, cx);
                return true;
            }
            "tab" if !m.control && !m.platform && !m.alt && !m.function => {
                let next_idx = if m.shift {
                    (current_idx + len - 1) % len
                } else {
                    (current_idx + 1) % len
                };
                if let Some((selected, _)) = self.crop_dialog() {
                    *selected = next_idx;
                }
                self.focus_crop_stop(stops[next_idx], window, cx);
                cx.notify();
                return true;
            }
            _ if in_field => return false,
            "up" | "down" if !m.modified() => {
                let next_idx = if key == "up" {
                    (current_idx + len - 1) % len
                } else {
                    (current_idx + 1) % len
                };
                if let Some((selected, crop)) = self.crop_dialog() {
                    *selected = next_idx;
                    if let (FocusStop::Scope(_), FocusStop::Scope(next_scope)) =
                        (current_stop, stops[next_idx])
                    {
                        crop.scope = next_scope;
                        crop.auto_switched_from_current = false;
                        crop.sync_mirror_to_scope();
                        crop.error = false;
                    }
                }
                if stops[next_idx] == FocusStop::Mirror {
                    self.focus_crop_stop(FocusStop::Mirror, window, cx);
                } else if let Some(dialog) = &self.controls.dialog {
                    let focus = dialog.focus.clone();
                    window.focus(&focus, cx);
                }
                cx.notify();
                return true;
            }
            "left" | "right" if !m.control && !m.platform && !m.alt => {
                let delta: isize = if key == "left" { -1 } else { 1 };
                match current_stop {
                    FocusStop::Margin(side) => {
                        let step = self
                            .crop_dialog()
                            .map(|(_, c)| c.unit.step())
                            .unwrap_or(1.0);
                        let by = if m.shift { 10.0 * step } else { step } * delta as f64;
                        self.step_crop_margin(side, by, window, cx);
                    }
                    FocusStop::Unit => {
                        let next_unit = self.crop_dialog().map(|(_, c)| {
                            let idx = Unit::ALL.iter().position(|u| *u == c.unit).unwrap_or(0);
                            Unit::ALL[(idx as isize + delta).rem_euclid(Unit::ALL.len() as isize)
                                as usize]
                        });
                        if let Some(u) = next_unit {
                            self.set_crop_unit(u, window, cx);
                        }
                    }
                    FocusStop::Scope(_) => {
                        let next_scope = self.crop_dialog().map(|(_, c)| {
                            let choices = c.scope_choices();
                            let idx = choices.iter().position(|s| *s == c.scope).unwrap_or(0);
                            choices
                                [(idx as isize + delta).rem_euclid(choices.len() as isize) as usize]
                        });
                        if let Some(s) = next_scope {
                            self.select_crop_scope(s, window, cx);
                        }
                    }
                    FocusStop::Remove | FocusStop::Cancel | FocusStop::Apply => {
                        let buttons = [FocusStop::Remove, FocusStop::Cancel, FocusStop::Apply];
                        let pos = buttons.iter().position(|b| *b == current_stop).unwrap_or(0);
                        let next_btn = buttons
                            [(pos as isize + delta).rem_euclid(buttons.len() as isize) as usize];
                        if let Some((selected, _)) = self.crop_dialog()
                            && let Some(idx) = stops.iter().position(|s| *s == next_btn)
                        {
                            *selected = idx;
                        }
                    }
                    FocusStop::Range | FocusStop::Mirror => {}
                }
                cx.notify();
                return true;
            }
            "enter" | "space" if !event.is_held && !m.modified() => {
                if in_mirror {
                    // The focused ui::Checkbox owns keyboard activation on KeyUp; returning false
                    // prevents double-toggling or leaking Enter to another dialog stop.
                    return false;
                }
                match current_stop {
                    FocusStop::Margin(side) => {
                        self.focus_crop_stop(FocusStop::Margin(side), window, cx);
                    }
                    FocusStop::Unit => {
                        let next_unit = self.crop_dialog().map(|(_, c)| {
                            let idx = Unit::ALL.iter().position(|u| *u == c.unit).unwrap_or(0);
                            Unit::ALL[(idx + 1) % Unit::ALL.len()]
                        });
                        if let Some(u) = next_unit {
                            self.set_crop_unit(u, window, cx);
                        }
                    }
                    FocusStop::Scope(scope) => self.select_crop_scope(scope, window, cx),
                    FocusStop::Range => self.select_crop_scope(Scope::Range, window, cx),
                    FocusStop::Mirror => {
                        if let Some(next) =
                            self.crop_dialog().map(|(_, crop)| !crop.mirror_effective())
                        {
                            self.set_crop_mirror(next, window, cx);
                        }
                    }
                    FocusStop::Remove => self.crop_remove(window, cx),
                    FocusStop::Cancel => self.dismiss(window, cx),
                    FocusStop::Apply => self.crop_apply(window, cx),
                }
                cx.notify();
                return true;
            }
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn crop_overlay(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let shared = self.shared().cloned();
        let Some((_, crop)) = self.crop_dialog() else {
            return div().into_any_element();
        };
        let pages = if matches!(crop.stage, Stage::Edit) {
            crop.pages()
        } else {
            Vec::new()
        };
        let mirror_effective = crop.mirror_effective();
        let opposite = mirror_effective
            .then_some(&pages)
            .into_iter()
            .flatten()
            .map(|&i| i as usize + 1)
            .find(|page| page % 2 != crop.current % 2)
            .and_then(|page| {
                let doc = shared.as_ref()?.read(cx);
                doc.current(crop.targets.generation).ok()?;
                let kept = &mut crop.fields.as_mut()?.opposite;
                if kept.wanted_key() == Some(&page) {
                    return None;
                }
                if let Some((&key, result)) = kept.current_entry()
                    && key == page
                {
                    return *result;
                }
                let (path, lease) = doc.view_source();
                kept.load(
                    page,
                    cx,
                    |v| Some(&mut v.crop_dialog()?.1.fields.as_mut()?.opposite),
                    move || {
                        let _lease = lease;
                        Geometry::read(&path, page).ok()
                    },
                    |_, _, result, _| result,
                );
                *kept.current()?
            });
        let Some(dialog) = self.controls.dialog.as_ref() else {
            return div().into_any_element();
        };
        let Panel::Crop(crop) = &dialog.panel else {
            return div().into_any_element();
        };
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        if !matches!(crop.stage, Stage::Edit) {
            return self.crop_selection(dialog, crop, theme, cx);
        }
        let scale = active.scale();
        let palette = crate::ui::contrast::palette(active.dark);
        let strings = active.strings.clone();
        let pad = |value: f32| px(value * scale);
        let view = cx.entity();

        let margins = crop.margins();
        let has_usable_margins = margins.is_some();
        let has_pages = !pages.is_empty();
        let is_valid = has_usable_margins && has_pages;
        let range_invalid = crop.range_invalid();

        let stops = crop.focus_stops();
        let active_stop = dialog
            .focus
            .is_focused(window)
            .then(|| stops.get(dialog.selected).copied())
            .flatten();

        // Live preview geometry matching Stable `PdfCropDialog.vue`.
        let preview_w = tokens::CROP_DIALOG_INPUT_WIDTH * scale;
        let Some(reference) = crop.geometry.as_deref() else {
            return div().into_any_element();
        };
        let aspect = reference.display_aspect_ratio();
        let preview_h = (preview_w / aspect as f32).clamp(48.0 * scale, 220.0 * scale);
        let current_rect = reference.current_crop_preview();
        let area_rect = reference.margins_preview(crop.margins_pt);
        let opposite = opposite.zip(margins);
        let dash_color: Hsla = Hsla::from(rgba(palette.text_muted)).opacity(0.6);
        let current_fill: Hsla = Hsla::from(rgba(palette.bg_muted)).opacity(0.65);

        let render_preview_page = |page_id: &'static str,
                                   area_id: &'static str,
                                   w: f32,
                                   h: f32,
                                   show_current: bool,
                                   rect: NormalizedRect| {
            let inner_w = (w - 2.0).max(1.0);
            let inner_h = (h - 2.0).max(1.0);
            div()
                .id(page_id)
                .debug_selector(move || page_id.into())
                .relative()
                .flex_none()
                .w(px(w))
                .h(px(h))
                .border_1()
                .border_color(theme.border)
                .rounded(pad(tokens::RADIUS_SM))
                .bg(rgba(palette.bg))
                .overflow_hidden()
                .when(show_current, |el| {
                    el.when_some(current_rect, |el, rect| {
                        el.child(
                            div()
                                .id("crop-preview-current")
                                .debug_selector(|| "crop-preview-current".into())
                                .absolute()
                                .left(px(rect.x as f32 * inner_w))
                                .top(px(rect.y as f32 * inner_h))
                                .w(px(rect.width as f32 * inner_w))
                                .h(px(rect.height as f32 * inner_h))
                                .bg(current_fill)
                                .child(
                                    canvas(
                                        |_, _, _| (),
                                        move |bounds, _, window, _| {
                                            paint_dashed_rect(window, bounds, px(1.0), dash_color);
                                        },
                                    )
                                    .size_full(),
                                ),
                        )
                    })
                })
                .child(
                    div()
                        .id(area_id)
                        .debug_selector(move || area_id.into())
                        .absolute()
                        .left(px(rect.x as f32 * inner_w))
                        .top(px(rect.y as f32 * inner_h))
                        .w(px(rect.width as f32 * inner_w))
                        .h(px(rect.height as f32 * inner_h))
                        .bg(theme.raised.on)
                        .border(pad(tokens::DROP_INDICATOR_HEIGHT))
                        .border_color(theme.primary),
                )
        };

        let pair_w = (preview_w * 0.75).round();
        let pair_gap = tokens::SPACE_3XL * scale;
        let preview_col_w = if opposite.is_some() {
            pair_w * 2.0 + pair_gap
        } else {
            preview_w
        };
        let preview_container = if let Some((other, margins)) = opposite {
            let m = margins.facing(
                selection::normalize_crop_rotation(reference.rotation),
                selection::normalize_crop_rotation(other.rotation),
                true,
            );
            let pair_h = |ratio: f64| (pair_w / ratio as f32).clamp(48.0 * scale, 196.0 * scale);
            let drawn_is_even = crop.current.is_multiple_of(2);
            let drawn = render_preview_page(
                "crop-preview-page",
                "crop-preview-area",
                pair_w,
                pair_h(aspect),
                true,
                area_rect,
            );
            let other = render_preview_page(
                "crop-preview-mirror-page",
                "crop-preview-mirror-area",
                pair_w,
                pair_h(other.display_aspect_ratio()),
                false,
                other.margins_preview([m.top, m.bottom, m.left, m.right]),
            );
            let (even_page, odd_page) = if drawn_is_even {
                (drawn, other)
            } else {
                (other, drawn)
            };
            let labeled = |id: &'static str, page: gpui::Stateful<gpui::Div>, caption: String| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(pad(tokens::SPACE_SM))
                    .child(page)
                    .child(
                        div()
                            .text_size(pad(tokens::TEXT_SIZE_CAPTION))
                            .line_height(relative(tokens::LINE_HEIGHT_XS))
                            .text_color(theme.muted)
                            .child(caption),
                    )
            };
            div()
                .id("crop-preview-container")
                .flex()
                .flex_row()
                .items_start()
                .flex_none()
                .w(px(pair_w * 2.0 + pair_gap))
                .gap(px(pair_gap))
                .child(labeled(
                    "crop-preview-even",
                    even_page,
                    strings.text("crop.previewEven").to_owned(),
                ))
                .child(labeled(
                    "crop-preview-odd",
                    odd_page,
                    strings.text("crop.previewOdd").to_owned(),
                ))
        } else {
            div()
                .id("crop-preview-container")
                .flex_none()
                .w(px(preview_w))
                .child(render_preview_page(
                    "crop-preview-page",
                    "crop-preview-area",
                    preview_w,
                    preview_h,
                    true,
                    area_rect,
                ))
        };

        // Right column: Margins title + 4 horizontal rows (label + ui::NumberField).
        let mut margins_col = div()
            .id("crop-margins")
            .role(Role::Group)
            .aria_label(SharedString::from(strings.text("crop.margins").to_owned()))
            .flex()
            .flex_1()
            .flex_col()
            .min_w_0()
            .gap(pad(tokens::SPACE_3XL))
            .child(
                div()
                    .mb(pad(tokens::SPACE_3XS))
                    .text_size(pad(tokens::TEXT_SIZE_BODY))
                    .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.strong)
                    .child(strings.text("crop.margins").to_owned()),
            );

        if let Some(fields) = &crop.fields {
            for (side, key) in MARGIN_KEYS.iter().enumerate() {
                let label = strings.text(key).to_owned();
                let focus_handle = fields.margins[side].focus_handle(cx);
                margins_col = margins_col.child(
                    div()
                        .id(("crop-margin-row", side))
                        .flex()
                        .items_center()
                        .justify_start()
                        .gap(pad(tokens::SPACE_3XL))
                        .child(
                            div()
                                .flex_none()
                                .w(pad(tokens::CROP_MARGIN_LABEL_WIDTH))
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(pad(tokens::FONT_SIZE_SM))
                                .line_height(relative(tokens::LINE_HEIGHT_SM))
                                .text_color(theme.text)
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    ui::focus_on_press(&focus_handle, window, cx);
                                })
                                .child(label.clone()),
                        )
                        .child(
                            ui::number_field(
                                &fields.margins[side],
                                MARGIN_IDS[side],
                                label,
                                "",
                                "",
                                cx,
                            )
                            .steppers(false)
                            .invalid(!has_usable_margins)
                            .width(pad(tokens::CROP_MARGIN_INPUT_WIDTH)),
                        ),
                );
            }
        }

        // Responsive top main section: match ui::Dialog's exact inner body width so neither the
        // single preview nor the wider dual Even/Odd preview ever overflows the right edge.
        let viewport_w = f32::from(window.viewport_size().width);
        let dialog_w = (tokens::MODAL_MAX_WIDTH * scale)
            .min(viewport_w - tokens::OVERLAY_VIEWPORT_GUTTER)
            .max(0.0);
        let dialog_padding = if viewport_w >= 40.0 * tokens::FONT_SIZE_BASE {
            tokens::SPACE_16XL
        } else {
            tokens::SPACE_12XL
        };
        let dialog_inner_w =
            (dialog_w - 2.0 - 2.0 * (dialog_padding + tokens::SCROLLBAR_SIZE) * scale).max(0.0);
        let margins_min_w =
            (tokens::CROP_MARGIN_LABEL_WIDTH + tokens::SPACE_3XL + tokens::CROP_MARGIN_INPUT_WIDTH)
                * scale;
        let required_row_w = preview_col_w + tokens::SPACE_12XL * scale + margins_min_w;
        let wide = dialog_inner_w >= required_row_w;
        let main_section = div()
            .id("crop-main")
            .flex()
            .when_else(wide, |el| el.flex_row(), |el| el.flex_col())
            .items_start()
            .gap(pad(tokens::SPACE_12XL))
            .child(preview_container)
            .child(margins_col);

        // Units selector (`pt`, `mm`, `in`) via horizontal `ui::RadioGroup`,
        // matching Stable's `<AppRadioGroup orientation="horizontal">`.
        let active_unit_index = active_stop.and_then(|stop| {
            (stop == FocusStop::Unit)
                .then(|| Unit::ALL.iter().position(|u| *u == crop.unit))
                .flatten()
        });
        let mut units_section = ui::RadioGroup::new(
            "crop-unit-group",
            strings.text("crop.units").to_owned(),
            active_unit_index,
        )
        .horizontal()
        .hide_legend(true);
        for (index, unit_option) in Unit::ALL.into_iter().enumerate() {
            let entity = view.clone();
            units_section = units_section.option(ui::ChoiceRow::new(
                ("crop-unit-option", index),
                strings.text(unit_option.label_key()).to_owned(),
                crop.unit == unit_option,
                move |window, cx| {
                    entity.update(cx, |viewer, cx| {
                        viewer.set_crop_unit(unit_option, window, cx);
                    });
                },
            ));
        }

        // Page scope section matching `PdfPageScopeRadioGroup.vue`.
        let scope_choices = [
            Scope::All,
            Scope::Current,
            Scope::Even,
            Scope::Odd,
            Scope::Selected,
            Scope::Range,
        ];
        let active_scope_index = active_stop.and_then(|stop| match stop {
            FocusStop::Scope(s) => scope_choices.iter().position(|c| *c == s),
            _ => None,
        });
        let mut scope_group = ui::RadioGroup::new(
            "crop-scope-group",
            strings.text("crop.applyTo").to_owned(),
            active_scope_index,
        );
        for (index, scope_choice) in scope_choices.into_iter().enumerate() {
            let entity = view.clone();
            scope_group = scope_group.option(
                ui::ChoiceRow::new(
                    ("crop-scope-option", index),
                    crop.scope_option_label(scope_choice, &strings),
                    crop.scope == scope_choice,
                    move |window, cx| {
                        entity.update(cx, |viewer, cx| {
                            viewer.select_crop_scope(scope_choice, window, cx);
                        });
                    },
                )
                .disabled(scope_choice == Scope::Selected && !crop.has_selected_scope()),
            );
        }

        let mut scope_section = div()
            .id("crop-scope-section")
            .flex()
            .flex_col()
            .flex_none()
            .gap(pad(tokens::SPACE_3XL))
            .pt(pad(tokens::SPACE_12XL))
            .border_t_1()
            .border_color(theme.border)
            .child(scope_group);

        if let Some(fields) = &crop.fields {
            scope_section = scope_section.child(
                div()
                    .id("crop-range-container")
                    .debug_selector(|| "crop-range-input".into())
                    .flex_none()
                    .ml(pad(tokens::SPACE_16XL))
                    .max_w(pad(tokens::CONTENT_WIDTH_XS))
                    .child(
                        ui::text_field(
                            &fields.range,
                            "crop-range-field",
                            strings.text("crop.rangePlaceholder").to_owned(),
                            cx,
                        )
                        .invalid(range_invalid),
                    ),
            );
        }

        let can_mirror = crop.can_toggle_mirror();
        let mirror_view = view.clone();
        let mut mirror_checkbox = ui::Checkbox::new("crop-mirror-checkbox", mirror_effective)
            .size(ui::CheckboxSize::Sm)
            .label(strings.text("crop.mirrorMargins").to_owned())
            .disabled(!can_mirror)
            .on_change(move |checked, window, cx| {
                mirror_view.update(cx, |viewer, cx| {
                    viewer.set_crop_mirror(checked, window, cx);
                });
            });
        if let Some(fields) = &crop.fields {
            mirror_checkbox = mirror_checkbox.focus_handle(fields.mirror.clone());
        }
        scope_section = scope_section.child(
            div()
                .id("crop-mirror-row")
                .flex_none()
                .pt(pad(tokens::SPACE_SM))
                .child(mirror_checkbox),
        );

        if range_invalid {
            let msg = strings
                .text("crop.invalidRange")
                .replace("{total}", &strings.format_uint(crop.count as u64));
            scope_section = scope_section.child(
                div()
                    .id("crop-range-error")
                    .debug_selector(|| "crop-range-error".into())
                    .message(Voice::Alert, msg.clone())
                    .flex_none()
                    .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_XS))
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(msg),
            );
        }

        let mut layout = div()
            .id("crop-layout")
            .flex()
            .flex_col()
            .gap(pad(tokens::SPACE_12XL))
            .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                viewer.crop_apply(window, cx);
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                viewer.dismiss(window, cx);
            }))
            .child(main_section);

        if !has_usable_margins {
            let msg = strings.text("crop.invalidMargins").to_owned();
            layout = layout.child(
                div()
                    .id("crop-margins-error")
                    .debug_selector(|| "crop-margins-error".into())
                    .message(Voice::Alert, msg.clone())
                    .flex_none()
                    .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_XS))
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(msg),
            );
        }

        layout = layout
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(pad(tokens::TEXT_SIZE_BODY))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_XS))
                            .text_color(theme.strong)
                            .child(strings.text("crop.units").to_owned()),
                    )
                    .child(units_section),
            )
            .child(scope_section);

        let selected_button = active_stop.and_then(|stop| match stop {
            FocusStop::Remove => Some(0),
            FocusStop::Cancel => Some(1),
            FocusStop::Apply => Some(2),
            _ => None,
        });

        let remove_view = view.clone();
        let cancel_view = view.clone();
        let apply_view = view.clone();
        let dismiss_view = view.clone();
        let bounds_view = view;

        ui::Dialog::new(&dialog.focus, strings.text("crop.dialogTitle").to_owned())
            .width(tokens::MODAL_MAX_WIDTH)
            .keyboard(false)
            .close_ring(false)
            .selected(selected_button)
            .child(layout)
            .button(
                DialogButton::secondary(
                    strings.text("crop.removeCrop").to_owned(),
                    move |w, cx| {
                        remove_view.update(cx, |viewer, cx| viewer.crop_remove(w, cx));
                    },
                )
                .leading()
                .disabled(!has_pages),
            )
            .button(DialogButton::ghost(
                strings.text("common.cancel").to_owned(),
                move |w, cx| {
                    cancel_view.update(cx, |viewer, cx| viewer.dismiss(w, cx));
                },
            ))
            .button(
                DialogButton::primary(strings.text("crop.apply").to_owned(), move |w, cx| {
                    apply_view.update(cx, |viewer, cx| viewer.crop_apply(w, cx));
                })
                .disabled(!is_valid),
            )
            .on_dismiss(strings.text("common.close").to_owned(), move |w, cx| {
                dismiss_view.update(cx, |viewer, cx| viewer.dismiss(w, cx));
            })
            .on_bounds(move |bounds, cx| {
                bounds_view.update(cx, |viewer, _| {
                    viewer.sidebar_bounds.insert("reader-dialog", bounds);
                });
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    fn page(rotation: u16) -> PageBox {
        PageBox {
            view_box: [0., 0., 200., 100.],
            rotation,
            user_unit: 1.,
        }
    }

    fn open_edit(
        viewer: &mut Viewer,
        targets: Targets,
        current: usize,
        geometry: Option<Geometry>,
        margins_pt: [f64; 4],
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        let mut crop = CropDialog::new(targets, current, viewer.pages());
        if let Some(geom) = geometry {
            crop.geometry = Some(Box::new(geom));
        }
        crop.margins_pt = margins_pt;
        crop.stage = Stage::Edit;
        viewer.show_panel(Panel::Crop(crop), window, cx);
        viewer.init_crop_edit_fields(window, cx);
        // Inert readers have no engine. Supply the uncropped second sheet for ordinary preview tests.
        if let Some(other) = viewer.pages().get(1).map(Geometry::from_page_box) {
            viewer
                .crop_dialog()
                .unwrap()
                .1
                .fields
                .as_mut()
                .unwrap()
                .opposite
                .set_ready(2, Some(other));
        }
    }

    #[test]
    fn margins_check_drawn_page_media_box_even_when_sibling_page_is_already_cropped() {
        let targets = Targets {
            pages: vec![1],
            generation: 0,
        };
        // Page 1 has a small visible view_box (e.g. already cropped), while drawn page 2
        // has a 400 x 200 physical MediaBox (200 x 100 with user_unit = 2).
        let mut second = page(90);
        second.user_unit = 2.;
        let mut crop = CropDialog::new(targets, 2, &[page(0), second]);
        crop.margins_pt = [40., 40., 130., 10.];
        assert!(crop.margins().is_some());
        crop.margins_pt[0] = 100.;
        assert!(crop.margins().is_some());
        // Applying to All pages must still accept margins valid for the drawn page's MediaBox
        // rather than refusing based on page 1's already-cropped visible view_box.
        crop.scope = Scope::All;
        assert!(crop.margins().is_some());
        assert_eq!(crop.pages(), [0, 1]);
        // Margins that collapse the drawn page itself are still refused.
        crop.margins_pt[0] = 160.;
        assert!(crop.margins().is_none(), "no height left on drawn page 2");
        crop.step_points(0, -200.);
        assert_eq!(crop.margins_pt[0], 0.);
        crop.step_points(0, -5.);
        assert_eq!(crop.margins_pt[0], 0., "a margin never goes below zero");
    }

    #[gpui::test]
    fn a_small_crop_drag_stays_armed_until_cancelled(cx: &mut gpui::TestAppContext) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::{Modifiers, point};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-drag", cx);
        let start = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::Crop),
                    Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let page = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds;
                page.origin + point(px(12.), px(12.))
            })
        });
        cx.run_until_parked();
        let end = start + point(px(4.), px(50.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controls.dialog_kind()),
            Some("crop")
        );
        cx.simulate_keystrokes("escape");
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controls.dialog_kind()),
            None
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_review_keeps_margin_keys_and_closes_without_applying(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-review", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    None,
                    [0.0; 4],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("right shift-right left tab shift-tab");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (selected, crop) = viewer.crop_dialog().unwrap();
                assert_eq!(*selected, 0);
                assert_eq!(crop.value(0), 10.);
                let top_focus = crop.fields.as_ref().unwrap().margins[0].focus_handle(cx);
                assert!(top_focus.is_focused(window));
                assert!(viewer.sidebar_bounds.contains_key("reader-dialog"));
            })
        });
        let close = cx.debug_bounds("dialog-close").expect("Crop close button");
        cx.simulate_click(close.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.controls.dialog_kind(), None);
            assert!(!viewer.edit_snapshot().unwrap().1.dirty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_cycles_even_odd_and_a_bounded_page_range(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            open_edit(
                viewer,
                Targets {
                    pages: vec![1, 3],
                    generation: 0,
                },
                2,
                None,
                [0.0; 4],
                window,
                cx,
            );
            let pages = |viewer: &mut Viewer| viewer.crop_dialog().unwrap().1.pages();
            assert_eq!(pages(viewer), [1, 3]);
            for (scope, expected) in [
                (Scope::All, vec![0, 1, 2, 3]),
                (Scope::Current, vec![1]),
                (Scope::Even, vec![1, 3]),
                (Scope::Odd, vec![0, 2]),
                (Scope::Selected, vec![1, 3]),
                (Scope::Range, vec![]),
            ] {
                viewer.select_crop_scope(scope, window, cx);
                assert_eq!(pages(viewer), expected);
            }
            let (_, crop) = viewer.crop_dialog().unwrap();
            for typed in ["2-4", " 2 – 4 ", "2—4", "2..4", "4-2"] {
                crop.range = typed.into();
                assert_eq!(crop.pages(), [1, 2, 3], "{typed}");
            }
            for typed in ["4-5", "0-2", "2,4", "2--4", "+2"] {
                crop.range = typed.into();
                assert!(crop.pages().is_empty(), "{typed}");
            }
            viewer.crop_remove(window, cx);
            assert!(viewer.crop_dialog().unwrap().1.error);
        });
    }

    #[gpui::test]
    fn a_crop_drawn_with_ticked_pages_is_for_those_pages(cx: &mut gpui::TestAppContext) {
        use self::selection::PdfBox;
        let geometry = || Geometry {
            media_box: PdfBox {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 400.0,
            },
            crop_box: None,
            rotation: 0,
            user_unit: 1.0,
        };
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            for (ticked, drawn_on, cropped, label) in [
                (vec![1, 3], 2, vec![1, 3], "Selected pages (2)"),
                (vec![1, 3], 1, vec![1, 3], "Selected pages (2)"),
                (vec![2], 1, vec![2], "Selected page (3)"),
                (vec![2], 3, vec![2], "Current page (3)"),
                (vec![], 4, vec![3], "Current page (4)"),
            ] {
                let targets = Targets {
                    pages: ticked,
                    generation: 0,
                };
                let crop = CropDialog::new(targets, 1, viewer.pages());
                viewer.show_panel(Panel::Crop(crop), window, cx);
                viewer.enter_crop_edit(drawn_on, geometry(), [10.; 4], window, cx);
                let strings = cx.global::<Settings>().active.strings.clone();
                let (_, crop) = viewer.crop_dialog().unwrap();
                assert_eq!(crop.pages(), cropped);
                assert!(crop.scope_choices().contains(&crop.scope));
                assert_eq!(crop.scope_option_label(crop.scope, &strings), label);
            }
        });
    }

    #[gpui::test]
    fn the_crop_command_tells_a_ticked_page_from_the_page_in_view(cx: &mut gpui::TestAppContext) {
        use self::selection::PdfBox;
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-ticked", cx);
        for (ticked, cropped) in [(vec![3], 2), (vec![], 0)] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.page = 2;
                    viewer.rail.selection.pages = ticked.into_iter().collect();
                    let target = viewer.document.as_ref().map(|doc| doc.id);
                    viewer.dispatch(
                        Action::Reader(Command::Crop),
                        Origin::Keyboard,
                        target,
                        window,
                        cx,
                    );
                    let geometry = Geometry {
                        media_box: PdfBox {
                            x: 0.0,
                            y: 0.0,
                            width: 612.0,
                            height: 792.0,
                        },
                        crop_box: None,
                        rotation: 0,
                        user_unit: 1.0,
                    };
                    viewer.enter_crop_edit(1, geometry, [10.; 4], window, cx);
                    assert_eq!(viewer.crop_dialog().unwrap().1.pages(), [cropped]);
                    viewer.dismiss(window, cx);
                });
            });
            cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn live_preview_renders_and_updates_bounds_when_margins_change(cx: &mut gpui::TestAppContext) {
        use self::selection::PdfBox;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-preview", cx);
        let geom = Geometry {
            media_box: PdfBox {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 400.0,
            },
            crop_box: Some(PdfBox {
                x: 10.0,
                y: 20.0,
                width: 180.0,
                height: 360.0,
            }),
            rotation: 0,
            user_unit: 1.0,
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    Some(geom),
                    [0.0, 0.0, 0.0, 0.0],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let page_bounds = cx
            .debug_bounds("crop-preview-page")
            .expect("preview page frame");
        assert!(
            cx.debug_bounds("crop-preview-current").is_some(),
            "dashed current cropBox rect renders when cropBox is present"
        );
        let initial_area = cx
            .debug_bounds("crop-preview-area")
            .expect("live crop area rect");
        assert!(page_bounds.size.width > px(0.));
        assert!(initial_area.size.width > px(0.));
        assert!(initial_area.size.height > px(0.));

        // Increase top and left margins through the real NumberFields; preview area shrinks and shifts.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, crop) = viewer.crop_dialog().unwrap();
                let top = crop.fields.as_ref().unwrap().margins[0].clone();
                let left = crop.fields.as_ref().unwrap().margins[2].clone();
                top.update(cx, |nf, cx| nf.step_by(80.0, window, cx));
                left.update(cx, |nf, cx| nf.step_by(40.0, window, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let updated_area = cx
            .debug_bounds("crop-preview-area")
            .expect("updated live crop area rect");
        assert!(
            updated_area.top() > initial_area.top(),
            "top margin shifts preview down"
        );
        assert!(
            updated_area.left() > initial_area.left(),
            "left margin shifts preview right"
        );
        assert!(
            updated_area.size.height < initial_area.size.height,
            "top margin shrinks preview height"
        );
        assert!(
            updated_area.size.width < initial_area.size.width,
            "left margin shrinks preview width"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn switching_units_converts_display_values_without_mutating_physical_points(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-units", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    None,
                    [72.0, 36.0, 18.0, 9.0],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Initial unit is pt: Top shows 72, and all 3 unit radios sit horizontally on one row.
        let pt_btn = cx
            .debug_bounds("crop-unit-option-0")
            .expect("pt unit radio");
        let mm_btn = cx
            .debug_bounds("crop-unit-option-1")
            .expect("mm unit radio");
        let in_btn = cx
            .debug_bounds("crop-unit-option-2")
            .expect("in unit radio");
        assert_eq!(pt_btn.top(), mm_btn.top(), "unit radios sit horizontally");
        assert_eq!(mm_btn.top(), in_btn.top(), "unit radios sit horizontally");
        assert!(pt_btn.right() < mm_btn.left() && mm_btn.right() < in_btn.left());

        let (initial_unit, initial_pts, initial_top, initial_entity_id) = cx.read(|cx| {
            let viewer = view.read(cx);
            let Panel::Crop(crop) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            let nf = &crop.fields.as_ref().unwrap().margins[0];
            (
                crop.unit,
                crop.margins_pt,
                nf.read(cx).value().unwrap(),
                nf.entity_id(),
            )
        });
        assert_eq!(initial_unit, Unit::Pt);
        assert_eq!(initial_pts, [72.0, 36.0, 18.0, 9.0]);
        assert!((initial_top - 72.0).abs() < 1e-6);

        // Click mm radio (index 1): updates in-place via set_config without recreating entity.
        cx.simulate_click(mm_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (unit, pts, top_mm, step_mm, mm_entity_id) = cx.read(|cx| {
            let viewer = view.read(cx);
            let Panel::Crop(crop) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            let nf = &crop.fields.as_ref().unwrap().margins[0];
            (
                crop.unit,
                crop.margins_pt,
                nf.read(cx).value().unwrap(),
                nf.read(cx).config().step,
                nf.entity_id(),
            )
        });
        assert_eq!(unit, Unit::Mm);
        assert_eq!(pts, [72.0, 36.0, 18.0, 9.0], "physical points stay exact");
        assert!((top_mm - 25.4).abs() < 0.05);
        assert_eq!(step_mm, 1.0);
        assert_eq!(
            mm_entity_id, initial_entity_id,
            "NumberField updated in place"
        );

        // Click in radio (index 2).
        let in_btn = cx
            .debug_bounds("crop-unit-option-2")
            .expect("in unit radio");
        cx.simulate_click(in_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (unit, pts, top_in, step_in, in_entity_id) = cx.read(|cx| {
            let viewer = view.read(cx);
            let Panel::Crop(crop) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            let nf = &crop.fields.as_ref().unwrap().margins[0];
            (
                crop.unit,
                crop.margins_pt,
                nf.read(cx).value().unwrap(),
                nf.read(cx).config().step,
                nf.entity_id(),
            )
        });
        assert_eq!(unit, Unit::In);
        assert_eq!(pts, [72.0, 36.0, 18.0, 9.0], "physical points stay exact");
        assert!((top_in - 1.0).abs() < 1e-6);
        assert_eq!(step_in, 0.01);
        assert_eq!(
            in_entity_id, initial_entity_id,
            "NumberField updated in place"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn permanent_range_field_focuses_to_range_scope_with_zero_layout_shift(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-scope-shift", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    None,
                    [0.0; 4],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Scope order: All (0), Current (1), Even (2), Odd (3), Selected (4, grey), Range (5).
        let _selected_radio = cx
            .debug_bounds("crop-scope-option-4")
            .expect("Selected radio stays in place");
        let last_radio = cx
            .debug_bounds("crop-scope-option-5")
            .expect("Range radio last");
        let range_bounds = cx
            .debug_bounds("crop-range-input")
            .expect("permanent range input");
        let body = cx
            .debug_bounds("dialog-body")
            .expect("scrolling dialog body");
        assert!(
            range_bounds.bottom() <= body.bottom(),
            "{range_bounds:?} exceeds {body:?}"
        );
        let footer_leading = cx
            .debug_bounds("dialog-footer-leading")
            .expect("leading footer");
        let footer_trailing = cx
            .debug_bounds("dialog-footer-trailing")
            .expect("trailing footer");
        assert!(
            range_bounds.top() >= last_radio.bottom(),
            "range field sits below Range radio"
        );
        assert!(
            range_bounds.left() > last_radio.left(),
            "range field is indented under Range label"
        );

        // Clicking All, Even, Odd keeps range input and footer bounds identical (zero shift).
        for option_id in [
            "crop-scope-option-0",
            "crop-scope-option-2",
            "crop-scope-option-3",
        ] {
            let option_bounds = cx.debug_bounds(option_id).unwrap();
            cx.simulate_click(option_bounds.center(), Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.debug_bounds("crop-range-input").unwrap(), range_bounds);
            assert_eq!(
                cx.debug_bounds("dialog-footer-leading").unwrap(),
                footer_leading
            );
            assert_eq!(
                cx.debug_bounds("dialog-footer-trailing").unwrap(),
                footer_trailing
            );
        }

        // Clicking the range field automatically switches scope to Scope::Range with zero shift.
        cx.simulate_click(range_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let read_scope = |cx: &gpui::App| {
            let viewer = view.read(cx);
            let Panel::Crop(crop) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            crop.scope
        };
        assert_eq!(cx.read(read_scope), Scope::Range);
        assert_eq!(cx.debug_bounds("crop-range-input").unwrap(), range_bounds);
        assert_eq!(
            cx.debug_bounds("dialog-footer-leading").unwrap(),
            footer_leading
        );
        assert_eq!(
            cx.debug_bounds("dialog-footer-trailing").unwrap(),
            footer_trailing
        );

        // Switching back to Current and focusing via AccessKit/window.focus also selects Scope::Range.
        let current_radio = cx.debug_bounds("crop-scope-option-1").unwrap();
        cx.simulate_click(current_radio.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(cx.read(read_scope), Scope::Current);

        cx.update(|window, cx| {
            let focus = {
                let viewer = view.read(cx);
                let Panel::Crop(crop) = &viewer.controls.dialog.as_ref().unwrap().panel else {
                    panic!("crop dialog expected");
                };
                crop.fields.as_ref().unwrap().range.focus_handle(cx)
            };
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.read(read_scope), Scope::Range);
        assert_eq!(cx.debug_bounds("crop-range-input").unwrap(), range_bounds);
        assert_eq!(
            cx.debug_bounds("dialog-footer-leading").unwrap(),
            footer_leading
        );
        assert_eq!(
            cx.debug_bounds("dialog-footer-trailing").unwrap(),
            footer_trailing
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn footer_has_leading_remove_trailing_cancel_and_guarded_apply(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-footer", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: 0,
                    },
                    1,
                    None,
                    [0.0; 4],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Button 0 = leading Remove Crop, Button 1 = trailing Cancel, Button 2 = trailing Apply.
        let remove = cx.debug_bounds("dialog-button-0").expect("Remove Crop");
        let cancel = cx.debug_bounds("dialog-button-1").expect("Cancel");
        let apply = cx.debug_bounds("dialog-button-2").expect("Apply");
        assert!(
            remove.right() < cancel.left(),
            "Remove Crop sits on the leading edge"
        );
        assert!(
            cancel.right() < apply.left(),
            "Cancel sits before Apply on the trailing edge"
        );

        // Collapse margins -> invalid alert appears and clicking Apply does not close the dialog.
        view.update(cx, |viewer, cx| {
            let (_, crop) = viewer.crop_dialog().unwrap();
            crop.margins_pt = [10000.0, 10000.0, 0.0, 0.0];
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("crop-margins-error").is_some(),
            "invalid margins alert renders"
        );
        let apply_disabled = cx.debug_bounds("dialog-button-2").unwrap();
        cx.simulate_click(apply_disabled.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).controls.dialog_kind()),
            Some("crop"),
            "disabled Apply refuses click on invalid margins"
        );

        // Restore valid margins, switch to Range with out-of-bounds value -> range error renders and Apply is disabled.
        view.update(cx, |viewer, cx| {
            let (_, crop) = viewer.crop_dialog().unwrap();
            crop.margins_pt = [10.0, 10.0, 10.0, 10.0];
            crop.scope = Scope::Range;
            crop.range = "999-1000".into();
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("crop-range-error").is_some(),
            "invalid range alert renders"
        );
        let apply_range_disabled = cx.debug_bounds("dialog-button-2").unwrap();
        cx.simulate_click(apply_range_disabled.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).controls.dialog_kind()),
            Some("crop"),
            "disabled Apply refuses click on invalid range"
        );

        // Clicking Cancel closes without applying or dirtying the document.
        let cancel_btn = cx.debug_bounds("dialog-button-1").unwrap();
        cx.simulate_click(cancel_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.controls.dialog_kind(), None);
            assert!(!viewer.edit_snapshot().unwrap().1.dirty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The crop dialog took page 2 when it opened. View B moves page 1 to the end while it is open in
    /// view A, which reads the new bytes; Apply in A refuses instead of cropping the page now at place 2.
    #[gpui::test]
    fn crop_refuses_pages_chosen_before_another_views_reorder(cx: &mut gpui::TestAppContext) {
        use crate::{
            shell::{catalog::Command, commands::Action},
            viewport::tab::tests::{linked, logged, operated},
        };
        let (linked, cx) = linked(cx, "crop-stale");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            let (shared, a) = (linked.shared.clone(), linked.a.clone());
            (shared, a, linked.log.clone(), linked.dir.clone())
        });
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::Crop),
                    crate::shell::commands::Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let (_, crop) = viewer.crop_dialog().expect("the crop dialog is open");
                assert_eq!(crop.pages(), [1]);
                crop.margins_pt = [10., 10., 10., 10.];
            })
        });
        let moved = crate::history::pages::PageMap::move_pages(4, &[0], 4).unwrap();
        cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
        cx.run_until_parked();
        assert_eq!(logged(&log, "tab-a", "reopened").len(), 1);
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                assert!(viewer.crop_dialog().is_some(), "the dialog stayed open");
                viewer.crop_apply(window, cx);
                assert!(viewer.controls.dialog.is_none(), "Apply closes it");
            })
        });
        assert!(
            !cx.update(|_, cx| shared.read(cx).paging()),
            "nothing is cropped"
        );
        assert_eq!(operated(&log, "tab-a"), [serde_json::json!([2])]);
        let refused = logged(&log, "tab-a", "page-operation-refused");
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0]["code"], "stale");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mirror_checkbox_switches_current_to_all_and_renders_facing_previews(
        cx: &mut gpui::TestAppContext,
    ) {
        use self::selection::PdfBox;
        use gpui::Modifiers;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-mirror", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let geom = Geometry {
            media_box: PdfBox {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 300.0,
            },
            crop_box: None,
            rotation: 0,
            user_unit: 1.0,
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                // The selected even sheet displays at 100 by 200 points, half the drawn width.
                viewer.document.as_mut().unwrap().pages[1] = page(90);
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: viewer.shown_generation(),
                    },
                    1,
                    Some(geom),
                    [10.0, 20.0, 60.0, 10.0],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.debug_bounds("crop-preview-mirror-page").is_none(),
            "single preview renders while mirror is off"
        );
        let mirror_box = cx
            .debug_bounds("crop-mirror-checkbox")
            .expect("mirror checkbox renders");
        cx.simulate_click(mirror_box.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (scope, mirrored) = cx.read(|cx| {
            let Panel::Crop(crop) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            (crop.scope, crop.mirror_effective())
        });
        assert_eq!(
            scope,
            Scope::All,
            "checking mirror from Current switches to All"
        );
        assert!(mirrored);

        // Drawn page is 1 (odd -> right card), mirrored page is even (left card).
        let odd_page = cx
            .debug_bounds("crop-preview-page")
            .expect("drawn odd preview page");
        let odd_area = cx
            .debug_bounds("crop-preview-area")
            .expect("drawn odd preview area");
        let even_page = cx
            .debug_bounds("crop-preview-mirror-page")
            .expect("mirrored even preview page");
        let even_area = cx
            .debug_bounds("crop-preview-mirror-area")
            .expect("mirrored even preview area");
        assert!(
            even_page.right() < odd_page.left(),
            "even preview sits on the left and odd on the right"
        );
        let odd_left_inset = odd_area.left() - odd_page.left();
        let odd_right_inset = odd_page.right() - odd_area.right();
        let even_left_inset = even_area.left() - even_page.left();
        let even_right_inset = even_page.right() - even_area.right();
        assert!(
            odd_left_inset > odd_right_inset,
            "odd page keeps larger left margin ({odd_left_inset:?} vs {odd_right_inset:?})"
        );
        assert!(
            even_right_inset > even_left_inset,
            "even page swaps to larger right margin ({even_right_inset:?} vs {even_left_inset:?})"
        );

        let fraction =
            f32::from(even_right_inset - px(1.)) / (f32::from(even_page.size.width) - 2.);
        assert!(
            (fraction - 0.60).abs() < 0.02,
            "60 points on a 100-point page: {fraction}"
        );

        // Switching to Even clears and disables mirroring; returning to All re-enables it unchecked.
        let even_radio = cx
            .debug_bounds("crop-scope-option-2")
            .expect("Even scope radio");
        cx.simulate_click(even_radio.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("crop-preview-mirror-page").is_none());
        cx.read(|cx| {
            let Panel::Crop(crop) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            assert!(!crop.can_toggle_mirror());
            assert!(!crop.mirror_effective());
        });

        // Single-page PDF and single-parity selection keep mirror disabled; mixed-parity selection enables it.
        let one_page = CropDialog::new(
            Targets {
                pages: vec![0],
                generation: 0,
            },
            1,
            &[page(0)],
        );
        assert!(!one_page.can_toggle_mirror());
        let same_parity = CropDialog::new(
            Targets {
                pages: vec![1, 3],
                generation: 0,
            },
            2,
            &[page(0), page(0), page(0), page(0)],
        );
        assert!(!same_parity.can_toggle_mirror());
        let mixed_parity = CropDialog::new(
            Targets {
                pages: vec![0, 1],
                generation: 0,
            },
            1,
            &[page(0), page(0), page(0), page(0)],
        );
        assert!(mixed_parity.can_toggle_mirror());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mirror_waits_for_the_opposite_media_box_before_showing_physical_margins(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-media", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                let mut second = page(0);
                second.view_box[2] = 100.;
                v.document.as_mut().unwrap().pages = vec![page(0), second];
                let targets = v.page_targets_at(1);
                open_edit(v, targets, 1, None, [0., 0., 60., 0.], window, cx);
                let kept = &mut v.crop_dialog().unwrap().1.fields.as_mut().unwrap().opposite;
                kept.forget();
                assert!(kept.begin(2, cx));
                v.set_crop_mirror(true, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("crop-preview-mirror-page").is_none());
        view.update(cx, |v, cx| {
            let mut geometry = Geometry::from_page_box(&page(0));
            geometry.crop_box = Some(Geometry::from_page_box(&v.pages()[1]).media_box);
            let kept = &mut v.crop_dialog().unwrap().1.fields.as_mut().unwrap().opposite;
            assert!(kept.land(2, Some(geometry)));
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let sheet = cx.debug_bounds("crop-preview-mirror-page").unwrap();
        let area = cx.debug_bounds("crop-preview-mirror-area").unwrap();
        let share =
            f32::from(sheet.right() - area.right() - px(1.)) / (f32::from(sheet.size.width) - 2.);
        assert!((share - 0.30).abs() < 0.02, "60 points of 200: {share}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mirrored_crop_preview_mirrors_horizontally_on_rotated_90_and_270_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        use self::selection::PdfBox;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-mirror-rot", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        // /Rotate 90: visual left=60 (phys bottom), right=10 (phys top), top=15 (phys left), bottom=25 (phys right).
        // /Rotate 270: visual left=60 (phys top), right=10 (phys bottom), top=15 (phys right), bottom=25 (phys left).
        for (rotation, margins_pt) in [
            (90, [10.0, 60.0, 15.0, 25.0]),
            (270, [60.0, 10.0, 25.0, 15.0]),
        ] {
            let geom = Geometry {
                media_box: PdfBox {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 200.0,
                },
                crop_box: None,
                rotation,
                user_unit: 1.0,
            };
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.document.as_mut().unwrap().pages[1].view_box = [0., 0., 200., 300.];
                    open_edit(
                        viewer,
                        Targets {
                            pages: vec![0],
                            generation: viewer.shown_generation(),
                        },
                        1,
                        Some(geom),
                        margins_pt,
                        window,
                        cx,
                    );
                    viewer.set_crop_mirror(true, window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let drawn_page = cx.debug_bounds("crop-preview-page").unwrap();
            let drawn_area = cx.debug_bounds("crop-preview-area").unwrap();
            let mirror_page = cx.debug_bounds("crop-preview-mirror-page").unwrap();
            let mirror_area = cx.debug_bounds("crop-preview-mirror-area").unwrap();

            let drawn_left = f32::from(drawn_area.left() - drawn_page.left());
            let drawn_right = f32::from(drawn_page.right() - drawn_area.right());
            let drawn_top = f32::from(drawn_area.top() - drawn_page.top());
            let drawn_bottom = f32::from(drawn_page.bottom() - drawn_area.bottom());

            let mirror_left = f32::from(mirror_area.left() - mirror_page.left());
            let mirror_right = f32::from(mirror_page.right() - mirror_area.right());
            let mirror_top = f32::from(mirror_area.top() - mirror_page.top());
            let mirror_bottom = f32::from(mirror_page.bottom() - mirror_area.bottom());

            assert!(
                drawn_left > drawn_right + 10.0,
                "rot {rotation}: drawn preview keeps larger visual left ({drawn_left} vs {drawn_right})"
            );
            assert!(
                mirror_right > mirror_left + 10.0,
                "rot {rotation}: mirror preview swaps to visual right ({mirror_left} vs {mirror_right})"
            );
            assert!(
                (drawn_top - mirror_top).abs() < 1.0 && (drawn_bottom - mirror_bottom).abs() < 1.0,
                "rot {rotation}: visual top/bottom unchanged ({drawn_top}/{drawn_bottom} vs {mirror_top}/{mirror_bottom})"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mirror_checkbox_owns_real_focus_toggles_via_space_and_enter_and_exposes_checkbox_a11y(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-mirror-a11y", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                open_edit(
                    viewer,
                    Targets {
                        pages: vec![0],
                        generation: viewer.shown_generation(),
                    },
                    1,
                    None,
                    [10.0, 20.0, 60.0, 10.0],
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Tab from Margin(0) through stops until FocusStop::Mirror is reached.
        let mirror_idx = cx.read(|cx| {
            let Panel::Crop(crop) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            crop.focus_stops()
                .iter()
                .position(|s| *s == FocusStop::Mirror)
                .unwrap()
        });
        for _ in 0..mirror_idx {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let dialog = view.read(cx).controls.dialog.as_ref().unwrap();
            let Panel::Crop(crop) = &dialog.panel else {
                panic!("crop dialog expected");
            };
            assert_eq!(
                crop.scope,
                Scope::Current,
                "Tabbing to Mirror must not clobber Scope::Current to Scope::Range"
            );
            assert!(
                crop.fields.as_ref().unwrap().mirror.is_focused(window),
                "Mirror checkbox must own the real FocusHandle when tabbed to"
            );
            assert!(
                !dialog.focus.is_focused(window),
                "dialog.focus must not hold focus instead of the checkbox"
            );
            let mirror_label = cx
                .global::<Settings>()
                .active
                .strings
                .text("crop.mirrorMargins");
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let (node_id, node) = tree["nodes"]
                .as_object()
                .unwrap()
                .iter()
                .find(|(_, n)| {
                    n["aria"]["role"] == "CheckBox" && n["aria"]["label"] == mirror_label
                })
                .expect("Mirror CheckBox node must exist in a11y tree");
            assert_eq!(
                tree["gpui_focus"],
                node_id.as_str(),
                "a11y focus must point at the Mirror CheckBox node"
            );
            assert_eq!(node["aria"]["toggled"], "False");
        });

        let press = |cx: &mut gpui::VisualTestContext, key: &str| {
            let keystroke = cx.update(|_, cx| {
                gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap()
            });
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };

        // Space toggles Mirror ON once and updates AccessKit toggled state to True.
        press(cx, "space");
        cx.update(|window, cx| {
            let Panel::Crop(crop) = &view.read(cx).controls.dialog.as_ref().unwrap().panel else {
                panic!("crop dialog expected");
            };
            assert!(crop.mirror_effective(), "Space must enable mirror");
            assert!(crop.fields.as_ref().unwrap().mirror.is_focused(window));
            let mirror_label = cx
                .global::<Settings>()
                .active
                .strings
                .text("crop.mirrorMargins");
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let (_, node) = tree["nodes"]
                .as_object()
                .unwrap()
                .iter()
                .find(|(_, n)| {
                    n["aria"]["role"] == "CheckBox" && n["aria"]["label"] == mirror_label
                })
                .unwrap();
            assert_eq!(node["aria"]["toggled"], "True");
        });

        // Enter toggles Mirror OFF once (without invoking Apply/Remove or double-toggling).
        press(cx, "enter");
        cx.update(|window, cx| {
            let dialog = view
                .read(cx)
                .controls
                .dialog
                .as_ref()
                .expect("dialog stays open");
            let Panel::Crop(crop) = &dialog.panel else {
                panic!("crop dialog expected");
            };
            assert!(
                !crop.mirror_effective(),
                "Enter must disable mirror cleanly"
            );
            assert_eq!(
                crop.scope,
                Scope::Current,
                "unchecking auto-switched Mirror via Enter must restore Scope::Current"
            );
            assert!(crop.fields.as_ref().unwrap().mirror.is_focused(window));
        });

        // Escape dismisses the dialog cleanly from the focused Mirror checkbox.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).controls.dialog_kind()), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mirrored_dual_preview_stacks_without_overflow_at_narrow_and_scaled_viewports(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-mirror-narrow", cx);
        cx.update(|window, _| window.activate_window());
        for (width, height, scale) in [
            (416.0_f32, 800.0_f32, 1.0_f32),
            (452.0, 800.0, 1.0),
            (640.0, 900.0, 1.5),
        ] {
            cx.update(|_, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
            });
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    open_edit(
                        viewer,
                        Targets {
                            pages: vec![0],
                            generation: viewer.shown_generation(),
                        },
                        1,
                        None,
                        [10.0, 20.0, 60.0, 10.0],
                        window,
                        cx,
                    );
                    viewer.set_crop_mirror(true, window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let body = cx.debug_bounds("dialog-body").expect("dialog body");
            let preview_even = cx.debug_bounds("crop-preview-mirror-page").unwrap();
            let preview_odd = cx.debug_bounds("crop-preview-page").unwrap();
            let top_margin = cx.debug_bounds("crop-margin-top").unwrap();
            assert!(
                top_margin.top() >= preview_odd.bottom().max(preview_even.bottom()),
                "at {width}x{height} scale {scale}: margins must stack below dual preview"
            );
            for id in MARGIN_IDS {
                let bounds = cx.debug_bounds(id).unwrap();
                assert!(
                    bounds.right() <= body.right() + px(1.0),
                    "at {width}x{height} scale {scale}: {id} overflows dialog body ({bounds:?} vs {body:?})"
                );
            }
            assert!(
                preview_odd.right() <= body.right() + px(1.0),
                "at {width}x{height} scale {scale}: dual preview overflows dialog body"
            );
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn range_mirror_requires_multi_page_span_and_unchecking_restores_auto_switched_current(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            open_edit(
                viewer,
                Targets {
                    pages: vec![1],
                    generation: 0,
                },
                2,
                None,
                [10.0, 10.0, 40.0, 10.0],
                window,
                cx,
            );
            // Checking Mirror from Scope::Current auto-switches to Scope::All; unchecking
            // immediately restores Scope::Current so Apply does not crop the whole PDF.
            assert_eq!(viewer.crop_dialog().unwrap().1.scope, Scope::Current);
            viewer.set_crop_mirror(true, window, cx);
            assert_eq!(viewer.crop_dialog().unwrap().1.scope, Scope::All);
            assert!(viewer.crop_dialog().unwrap().1.mirror_effective());
            viewer.set_crop_mirror(false, window, cx);
            assert_eq!(viewer.crop_dialog().unwrap().1.scope, Scope::Current);
            assert!(!viewer.crop_dialog().unwrap().1.mirror_effective());

            // If the user explicitly selects Scope::All after checking Mirror, unchecking keeps All.
            viewer.set_crop_mirror(true, window, cx);
            viewer.select_crop_scope(Scope::All, window, cx);
            viewer.set_crop_mirror(false, window, cx);
            assert_eq!(viewer.crop_dialog().unwrap().1.scope, Scope::All);

            // Scope::Range only supports mirroring on spans covering at least 2 pages.
            viewer.select_crop_scope(Scope::Range, window, cx);
            {
                let (_, crop) = viewer.crop_dialog().unwrap();
                crop.range = String::new();
                assert!(!crop.can_toggle_mirror());
                assert!(!crop.mirror_effective());

                crop.range = "2".into();
                assert!(!crop.can_toggle_mirror());
                assert!(!crop.mirror_effective());

                crop.range = "999".into();
                assert!(!crop.can_toggle_mirror());
                assert!(!crop.mirror_effective());

                crop.range = "1-2".into();
                assert!(crop.can_toggle_mirror());
            }
            viewer.set_crop_mirror(true, window, cx);
            assert!(viewer.crop_dialog().unwrap().1.mirror_effective());
            viewer.crop_dialog().unwrap().1.range = "2".into();
            assert!(!viewer.crop_dialog().unwrap().1.can_toggle_mirror());
            assert!(!viewer.crop_dialog().unwrap().1.mirror_effective());
        });
    }
}
