//! Numeric stepper input: Stable's `AppInputNumber` built on Next's native
//! [`Field`] (no `gpui_component::input`, keeping `gdiplus.dll` out of the
//! Windows executable).
//!
//! Features:
//! - Optional `min`/`max` bounds, configurable `step` and decimal `precision`.
//! - Optional `unit_suffix` (e.g. `"mm"`, `"°"`, `"%"`) inside the fixed-height frame.
//! - Locale-aware decimal formatting (`.` in English, `,` in the other 8 locales)
//!   while accepting both `.` and `,` on input.
//! - Monospace fixed-width digits, permanent 1 px border, and `BoxShadow` focus ring
//!   so stepping, hover, focus, and validation never shift surrounding controls.
//! - Keyboard stepping: Up/Down (`±step`), PageUp/PageDown (`±10*step`),
//!   Home/End (`min`/`max`), Enter (commit), Escape (revert).

use crate::{
    Access, ControlStates as _, Look, Theme,
    field::{self, Field},
    press::refuse,
    tokens::{
        CONTROL_HEIGHT_SM, CONTROL_HEIGHT_XS, CONTROL_ICON_SM, CONTROL_RADIUS, FOCUS_RING_WIDTH,
        FONT_SIZE_XS, ICON_SIZE_XS, OPACITY_DISABLED, SPACE_3XS, SPACE_6XL, SPACE_SM,
        TEXT_SIZE_BODY_SM,
    },
    tooltip::TooltipExt as _,
};
use gpui::{
    App, AppContext as _, BoxShadow, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton,
    ParentElement, Pixels, RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, point, prelude::FluentBuilder, px, svg,
};
use std::time::Duration;

const STEP_HOLD_DELAY: Duration = Duration::from_millis(400);
const STEP_HOLD_INTERVAL: Duration = Duration::from_millis(60);

/// Range, step, and empty-value rules for [`NumberField`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberFieldConfig {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: f64,
    /// Explicit decimal places; `None` infers precision from `step`.
    pub precision: Option<u8>,
    /// Whether clearing the field commits `None` (e.g. Automatic / mixed).
    pub allow_empty: bool,
}

impl Default for NumberFieldConfig {
    fn default() -> Self {
        Self {
            min: None,
            max: None,
            step: 1.0,
            precision: None,
            allow_empty: false,
        }
    }
}

impl NumberFieldConfig {
    pub fn range(min: f64, max: f64, step: f64) -> Self {
        Self {
            min: Some(min),
            max: Some(max),
            step: if step.is_finite() && step > 0.0 {
                step
            } else {
                1.0
            },
            precision: None,
            allow_empty: false,
        }
    }

    pub fn precision(mut self, precision: u8) -> Self {
        self.precision = Some(precision);
        self
    }

    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    fn effective_precision(self) -> u8 {
        if let Some(p) = self.precision {
            return p.min(6);
        }
        infer_step_precision(self.step)
    }

    fn in_range(self, value: f64) -> bool {
        if let Some(min) = self.min
            && value < min
        {
            return false;
        }
        if let Some(max) = self.max
            && value > max
        {
            return false;
        }
        true
    }

    fn round(self, value: f64) -> f64 {
        let factor = 10_f64.powi(i32::from(self.effective_precision()));
        let rounded = (value * factor).round() / factor;
        if rounded == 0.0 { 0.0 } else { rounded }
    }

    fn clamp_and_round(self, value: f64) -> f64 {
        let mut clamped = value;
        if let Some(min) = self.min {
            clamped = clamped.max(min);
        }
        if let Some(max) = self.max {
            clamped = clamped.min(max);
        }
        self.round(clamped)
    }
}

fn infer_step_precision(step: f64) -> u8 {
    if !step.is_finite() || step <= 0.0 {
        return 0;
    }
    let s = format!("{step:.6}");
    let trimmed = s.trim_end_matches('0');
    match trimmed.split_once('.') {
        Some((_, frac)) => frac.len().min(6) as u8,
        None => 0,
    }
}

pub fn digit(c: char) -> char {
    match c {
        // Both decimal blocks start at a multiple of 16.
        '٠'..='٩' | '۰'..='۹' => char::from(b'0' + (c as u8 & 15)),
        _ => c,
    }
}

/// Integer page fields accept digits only, never signs, decimals or exponents.
pub fn page_digits(text: &str) -> Option<String> {
    let digits: String = text.chars().filter(|&c| c != '٬').map(digit).collect();
    digits.bytes().all(|b| b.is_ascii_digit()).then_some(digits)
}

/// Parses a user-typed number accepting both `.` and `,` as decimal separator,
/// optional leading `+`/`-`/`−`, grouping spaces, and an optional trailing unit suffix.
pub fn parse_localized_number(raw: &str, unit_suffix: Option<&str>) -> Option<f64> {
    let mut text = raw.trim();
    if let Some(unit) = unit_suffix.map(str::trim).filter(|u| !u.is_empty())
        && let Some(stripped) = text.strip_suffix(unit)
    {
        text = stripped.trim_end();
    }
    if text.is_empty() {
        return None;
    }
    let cleaned: String = text
        .chars()
        .filter(|c| !matches!(c, ' ' | '\u{00a0}' | '\u{202f}' | '٬'))
        .map(|c| match c {
            ',' | '٫' => '.',
            '\u{2212}' => '-',
            other => digit(other),
        })
        .collect();
    let parsed = cleaned.parse::<f64>().ok()?;
    parsed
        .is_finite()
        .then_some(if parsed == 0.0 { 0.0 } else { parsed })
}

/// Rounds a non-negative finite `f64` using its shortest decimal representation
/// with half-away-from-zero rounding, matching ECMA-402 / `Intl.NumberFormat`
/// (`halfExpand`). Returns `(integer_digits, fraction_digits)`.
pub fn round_decimal_half_away(abs: f64, fraction_digits: usize) -> (String, String) {
    let scientific = format!("{abs:e}");
    let (mantissa, exp_str) = scientific
        .split_once('e')
        .expect("scientific format contains exponent");
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let digits: Vec<u8> = mantissa
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    if digits.is_empty() || digits.iter().all(|&d| d == 0) {
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }

    // Number of significant digits from digits[0] down to 10^(-fraction_digits).
    let cut = exp as i64 + 1 + fraction_digits as i64;
    if cut < 0 {
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }
    if cut == 0 {
        if digits[0] >= 5 {
            if fraction_digits == 0 {
                return ("1".to_owned(), String::new());
            }
            let mut frac = "0".repeat(fraction_digits - 1);
            frac.push('1');
            return ("0".to_owned(), frac);
        }
        return ("0".to_owned(), "0".repeat(fraction_digits));
    }

    let keep = cut as usize;
    let round_up = keep < digits.len() && digits[keep] >= 5;
    let mut kept = digits[..keep.min(digits.len())].to_vec();
    if kept.len() < keep {
        kept.resize(keep, 0);
    }
    if round_up {
        let mut carry = 1u8;
        for d in kept.iter_mut().rev() {
            let sum = *d + carry;
            if sum >= 10 {
                *d = sum - 10;
                carry = 1;
            } else {
                *d = sum;
                carry = 0;
                break;
            }
        }
        if carry > 0 {
            kept.insert(0, carry);
        }
    }

    let to_ascii = |slice: &[u8]| -> String { slice.iter().map(|&d| (b'0' + d) as char).collect() };
    if fraction_digits == 0 {
        (to_ascii(&kept), String::new())
    } else if kept.len() <= fraction_digits {
        let mut frac = "0".repeat(fraction_digits - kept.len());
        frac.push_str(&to_ascii(&kept));
        ("0".to_owned(), frac)
    } else {
        let split = kept.len() - fraction_digits;
        (to_ascii(&kept[..split]), to_ascii(&kept[split..]))
    }
}

/// Formats a finite floating-point number with up to `max_fraction_digits`
/// fractional digits using `decimal_sep`, trimming trailing zeros, with
/// half-away-from-zero rounding and no thousands grouping (for editable numeric
/// inputs such as [`NumberField`]).
pub fn format_decimal_plain(value: f64, max_fraction_digits: usize, decimal_sep: &str) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let negative = value.is_sign_negative();
    let (int_part, frac_full) = round_decimal_half_away(value.abs(), max_fraction_digits);
    let trimmed = frac_full.trim_end_matches('0');
    let frac_part = (!trimmed.is_empty()).then_some(trimmed);
    let is_zero = int_part.bytes().all(|b| b == b'0')
        && frac_part.is_none_or(|frac| frac.bytes().all(|b| b == b'0'));
    let sign = if negative && !is_zero { "-" } else { "" };
    match frac_part {
        Some(frac) => format!("{sign}{int_part}{decimal_sep}{frac}"),
        None => format!("{sign}{int_part}"),
    }
}

/// Formats `value` using `decimal_sep` (`"."` or `","`), trimming redundant trailing zeros
/// with ECMA-402 half-away-from-zero rounding via [`format_decimal_plain`].
pub fn format_localized_number(value: f64, precision: u8, decimal_sep: &str) -> String {
    format_decimal_plain(value, usize::from(precision.min(6)), decimal_sep)
}

/// Density matching Stable's `AppInputNumber` (`default` vs `compact` for dense grids).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NumberDensity {
    #[default]
    Default,
    Compact,
}

/// Emitted whenever the live parsed numeric value changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberChanged(pub Option<f64>);

/// Emitted when a numeric edit commits (stepper release, arrow key release, Enter, or blur).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberCommitted(pub Option<f64>);

/// Owned numeric stepper state built on Next's native [`Field`].
pub struct NumberField {
    field: Entity<Field>,
    config: NumberFieldConfig,
    /// Last committed baseline (restored on Escape; used to avoid redundant commit events).
    committed: Option<f64>,
    /// Live in-range numeric value while editing.
    value: Option<f64>,
    last_text: String,
    unit_suffix: Option<String>,
    /// True while arrow-key repeats or a held stepper button have updated `value`
    /// without yet emitting the single trailing [`NumberCommitted`].
    pending_step_commit: bool,
    /// Identifies which stepper button (`Some(true)` = increment, `Some(false)` = decrement)
    /// is currently held down so the opposite button's `on_mouse_up_out` never cancels it.
    active_stepper: Option<bool>,
    /// Remembers the stepper that just handled a pointer press so the trailing
    /// `ClickEvent` does not double-step (while AT-SPI synthetic clicks still step).
    consumed_click: Option<bool>,
    hold_task: Option<Task<()>>,
    blur: Option<(gpui::WindowId, Subscription)>,
    _observe: Subscription,
}

impl EventEmitter<NumberChanged> for NumberField {}
impl EventEmitter<NumberCommitted> for NumberField {}

impl Focusable for NumberField {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl NumberField {
    pub fn new(
        config: NumberFieldConfig,
        initial: Option<f64>,
        label: impl Into<String>,
        cx: &mut App,
    ) -> Entity<Self> {
        let label = label.into();
        let value = initial.map(|v| config.clamp_and_round(v));
        let sep = Look::of(cx).decimal;
        let text = value
            .map(|v| format_localized_number(v, config.effective_precision(), sep))
            .unwrap_or_default();
        cx.new(|cx| {
            let field = cx.new(|cx| Field::inline_number(&text, label, true, 1., cx));
            let observe = cx.observe(&field, |this: &mut Self, field, cx| {
                let Some(next_text) = field.read(cx).entry().map(str::to_owned) else {
                    return;
                };
                if next_text == this.last_text {
                    return;
                }
                this.last_text = next_text.clone();
                if next_text.trim().is_empty() {
                    if this.config.allow_empty && this.value.is_some() {
                        this.value = None;
                        cx.emit(NumberChanged(None));
                    }
                } else if let Some(parsed) =
                    parse_localized_number(&next_text, this.unit_suffix.as_deref())
                    && this.config.in_range(parsed)
                {
                    // Defer out-of-range clamping to commit so typing partial multi-digit
                    // numbers never overwrites the committed baseline or disables steppers.
                    let rounded = this.config.round(parsed);
                    if this.value != Some(rounded) {
                        this.value = Some(rounded);
                        cx.emit(NumberChanged(Some(rounded)));
                    }
                }
                cx.notify();
            });
            Self {
                field,
                config,
                committed: value,
                value,
                last_text: text,
                unit_suffix: None,
                pending_step_commit: false,
                active_stepper: None,
                consumed_click: None,
                hold_task: None,
                blur: None,
                _observe: observe,
            }
        })
    }

    fn ensure_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = window.window_handle().window_id();
        if self.blur.as_ref().is_some_and(|(id, _)| *id == window_id) {
            return;
        }
        let focus = self.field.focus_handle(cx);
        let sub = cx.on_blur(&focus, window, |this: &mut Self, window, cx| {
            let field = this.field.read(cx);
            if !field.is_disabled() && !field.is_composing() {
                this.commit(window, cx);
            }
        });
        self.blur = Some((window_id, sub));
    }

    pub fn field(&self) -> &Entity<Field> {
        &self.field
    }

    pub fn config(&self) -> NumberFieldConfig {
        self.config
    }

    pub fn value(&self) -> Option<f64> {
        self.value
    }

    /// Updates range, step, and decimal precision in place while preserving value
    /// and focus, without emitting change or commit events.
    pub fn set_config(
        &mut self,
        config: NumberFieldConfig,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.hold_task = None;
        self.pending_step_commit = false;
        self.active_stepper = None;
        self.consumed_click = None;
        self.config = config;
        self.committed = self.committed.map(|v| config.clamp_and_round(v));
        self.value = self.value.map(|v| config.clamp_and_round(v));
        let sep = Look::of(cx).decimal;
        let formatted = self
            .value
            .map(|v| format_localized_number(v, config.effective_precision(), sep))
            .unwrap_or_default();
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, window, cx);
        });
        cx.notify();
    }

    /// Programmatically syncs the value without emitting events.
    pub fn set_value(
        &mut self,
        value: Option<f64>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.hold_task = None;
        self.pending_step_commit = false;
        self.active_stepper = None;
        self.consumed_click = None;
        let clamped = value.map(|v| self.config.clamp_and_round(v));
        let sep = Look::of(cx).decimal;
        let formatted = clamped
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        self.committed = clamped;
        self.value = clamped;
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, window, cx)
        });
        cx.notify();
    }

    /// Applies one live step without committing yet, emitting [`NumberChanged`]
    /// if the value moved. Call [`Self::flush_step_commit`] on key/pointer release
    /// so holding an arrow key or stepper produces one [`NumberCommitted`] at the end.
    fn step_preview(
        &mut self,
        delta: f64,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let base = parse_localized_number(self.field.read(cx).text(), self.unit_suffix.as_deref())
            .or(self.value)
            .or(self.committed)
            .unwrap_or_else(|| self.config.min.unwrap_or(0.0));
        let next = self.config.clamp_and_round(base + delta);
        let sep = Look::of(cx).decimal;
        let formatted = format_localized_number(next, self.config.effective_precision(), sep);
        let value_changed = self.value != Some(next);
        self.pending_step_commit = true;
        self.value = Some(next);
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, window, cx);
        });
        if value_changed {
            cx.emit(NumberChanged(Some(next)));
        }
        cx.notify();
        value_changed
    }

    /// Emits a single [`NumberCommitted`] if any live step changed the value
    /// since the last committed baseline.
    fn flush_step_commit(&mut self, cx: &mut Context<Self>) {
        if !self.pending_step_commit {
            return;
        }
        self.pending_step_commit = false;
        if self.committed != self.value {
            self.committed = self.value;
            cx.emit(NumberCommitted(self.value));
            cx.notify();
        }
    }

    fn begin_stepper_hold(
        &mut self,
        is_increment: bool,
        delta: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_stepper = Some(is_increment);
        self.consumed_click = Some(is_increment);
        self.step_preview(delta, Some(window), cx);
        self.hold_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(STEP_HOLD_DELAY).await;
            loop {
                let keep_going = weak.update(cx, |this, cx| {
                    if this.field.read(cx).is_disabled()
                        || this.active_stepper != Some(is_increment)
                    {
                        this.hold_task = None;
                        this.active_stepper = None;
                        this.flush_step_commit(cx);
                        return false;
                    }
                    this.step_preview(delta, None, cx)
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(STEP_HOLD_INTERVAL).await;
            }
        }));
    }

    fn end_stepper_hold(
        &mut self,
        is_increment: bool,
        released_outside: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active_stepper != Some(is_increment) {
            return;
        }
        self.active_stepper = None;
        if released_outside && self.consumed_click == Some(is_increment) {
            self.consumed_click = None;
        }
        self.hold_task = None;
        self.flush_step_commit(cx);
    }

    fn cancel_hold_if_disabled(&mut self, cx: &mut Context<Self>) {
        if self.hold_task.is_some() || self.pending_step_commit || self.active_stepper.is_some() {
            self.hold_task = None;
            self.active_stepper = None;
            self.consumed_click = None;
            self.flush_step_commit(cx);
        }
    }

    /// Steps the current value by `delta` (clamped and rounded), emitting
    /// [`NumberChanged`] / [`NumberCommitted`] when the value changes.
    pub fn step_by(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.hold_task = None;
        self.step_preview(delta, Some(window), cx);
        self.flush_step_commit(cx);
    }

    /// Jumps to `target` (e.g. Home -> min, End -> max) and commits if changed.
    pub fn jump_to(&mut self, target: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.hold_task = None;
        self.pending_step_commit = false;
        let next = self.config.clamp_and_round(target);
        let sep = Look::of(cx).decimal;
        let formatted = format_localized_number(next, self.config.effective_precision(), sep);
        let value_changed = self.value != Some(next);
        let committed_changed = self.committed != Some(next);
        self.committed = Some(next);
        self.value = Some(next);
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
        if value_changed {
            cx.emit(NumberChanged(Some(next)));
        }
        if committed_changed {
            cx.emit(NumberCommitted(Some(next)));
        }
        cx.notify();
    }

    /// Parses and clamps the current input text, normalizes its display formatting,
    /// and emits [`NumberCommitted`] only when the committed value changed.
    /// Invalid non-empty text reverts to the last committed baseline.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.commit_with(Some(window), cx, true);
    }

    /// Synchronously commits any pending input text or stepper edit without queuing a
    /// deferred [`NumberCommitted`] event, returning `Some(value)` only when the committed
    /// value changed. Callers that must apply the value before changing scope or starting
    /// an action use this single commit entry instead of duplicating parsing or clamping.
    pub fn commit_value(&mut self, cx: &mut Context<Self>) -> Option<Option<f64>> {
        self.commit_with(None, cx, false)
    }

    /// The value the text stands for. Text that is no number stands for the committed one.
    fn entered(&self, raw: &str) -> Option<f64> {
        if raw.trim().is_empty() {
            return if self.config.allow_empty {
                None
            } else {
                self.committed
            };
        }
        parse_localized_number(raw, self.unit_suffix.as_deref())
            .map(|parsed| self.config.clamp_and_round(parsed))
            .or(self.committed)
    }

    /// Whether the text holds a number that is not committed yet.
    pub fn typed(&self, cx: &App) -> bool {
        let field = self.field.read(cx);
        !field.is_composing()
            && self
                .entered(field.text())
                .is_some_and(|value| self.committed != Some(value))
    }

    fn commit_with(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        emit: bool,
    ) -> Option<Option<f64>> {
        let raw = self.field.read(cx).entry()?.to_owned();
        let next = self.entered(&raw);
        let sep = Look::of(cx).decimal;
        let formatted = next
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        let value_changed = self.value != next;
        let committed_changed = self.committed != next;
        if !value_changed
            && !committed_changed
            && raw == formatted
            && !self.pending_step_commit
            && self.hold_task.is_none()
            && self.active_stepper.is_none()
        {
            return None;
        }
        self.hold_task = None;
        self.pending_step_commit = false;
        self.active_stepper = None;
        self.consumed_click = None;
        self.committed = next;
        self.value = next;
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, window, cx);
        });
        if value_changed {
            cx.emit(NumberChanged(next));
        }
        if emit && committed_changed {
            cx.emit(NumberCommitted(next));
        }
        cx.notify();
        committed_changed.then_some(next)
    }

    /// Reverts uncommitted edits back to the last committed baseline.
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hold_task = None;
        self.pending_step_commit = false;
        self.active_stepper = None;
        self.consumed_click = None;
        let sep = Look::of(cx).decimal;
        let formatted = self
            .committed
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        let value_changed = self.value != self.committed;
        self.value = self.committed;
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
        if value_changed {
            cx.emit(NumberChanged(self.committed));
        }
        cx.notify();
    }
}

/// Renders a [`NumberField`] with optional `-`/`+` steppers and unit suffix.
pub fn number_field(
    entity: &Entity<NumberField>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    decrement_label: impl Into<SharedString>,
    increment_label: impl Into<SharedString>,
    _cx: &App,
) -> NumberFieldElement {
    NumberFieldElement {
        entity: entity.clone(),
        id: id.into(),
        label: label.into(),
        decrement_label: decrement_label.into(),
        increment_label: increment_label.into(),
        placeholder: None,
        unit_suffix: None,
        density: NumberDensity::Default,
        steppers: true,
        tight_steppers: false,
        disabled: false,
        invalid: false,
        width: None,
    }
}

/// Builder element returned by [`number_field`].
#[derive(IntoElement)]
pub struct NumberFieldElement {
    entity: Entity<NumberField>,
    id: ElementId,
    label: SharedString,
    decrement_label: SharedString,
    increment_label: SharedString,
    placeholder: Option<SharedString>,
    unit_suffix: Option<SharedString>,
    density: NumberDensity,
    steppers: bool,
    tight_steppers: bool,
    disabled: bool,
    invalid: bool,
    width: Option<Pixels>,
}

impl NumberFieldElement {
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn unit_suffix(mut self, suffix: impl Into<SharedString>) -> Self {
        self.unit_suffix = Some(suffix.into());
        self
    }

    pub fn density(mut self, density: NumberDensity) -> Self {
        self.density = density;
        self
    }

    /// Convenience for `.density(NumberDensity::Compact)` (Stable's `size="xs"` 24 px height
    /// with 12 px text, matching `FieldFrame::compact()` and `SelectElement::compact()`).
    pub fn compact(mut self) -> Self {
        self.density = NumberDensity::Compact;
        self
    }

    /// Reclaim chrome space without changing the selected font size.
    pub fn tight_steppers(mut self, tight: bool) -> Self {
        self.tight_steppers = tight;
        self
    }

    pub fn steppers(mut self, show: bool) -> Self {
        self.steppers = show;
        self
    }

    /// Whether the value may be changed now. What may not is grey and takes no focus.
    pub fn access(mut self, access: Access) -> Self {
        self.disabled = access == Access::ReadOnly;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }
}

impl RenderOnce for NumberFieldElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let look = Look::of(cx);
        let (dark, scale) = (look.dark, look.scale(window));
        let theme = Theme::new(dark);
        let s = |v: f32| px(v * scale);

        let (field, config, current_val, suffix_changed) = {
            let read = self.entity.read(cx);
            (
                read.field.clone(),
                read.config,
                read.value,
                read.unit_suffix.as_deref() != self.unit_suffix.as_deref(),
            )
        };
        let compact = self.density == NumberDensity::Compact;
        let centered = self.steppers;
        let needs_layout = field
            .read(cx)
            .needs_inline_number_layout(centered, compact, scale);
        let needs_disabled = field.read(cx).is_disabled() != self.disabled;
        if needs_layout || needs_disabled {
            let disabled = self.disabled;
            field.update(cx, |f, cx| {
                f.set_inline_number_layout(centered, compact, scale, cx);
                f.set_disabled(disabled, Some(window), cx);
            });
            if disabled {
                let entity = self.entity.clone();
                cx.defer(move |cx| {
                    entity.update(cx, |this, cx| this.cancel_hold_if_disabled(cx));
                });
            }
        }
        let field_focus = field.focus_handle(cx);
        let focused = !self.disabled && field_focus.is_focused(window);
        let is_empty = field.read(cx).text().is_empty();

        // Subscribe directly to blur so leaving the field (click elsewhere, Tab,
        // panel/tab switch, or unmounting the control while focused) always commits.
        self.entity
            .update(cx, |this, cx| this.ensure_blur(window, cx));

        if suffix_changed {
            let suffix = self.unit_suffix.as_ref().map(|s| s.to_string());
            let suffix_entity = self.entity.clone();
            cx.defer(move |cx| {
                suffix_entity.update(cx, |this, _| this.unit_suffix = suffix);
            });
        }

        let at_min = config
            .min
            .zip(current_val)
            .is_some_and(|(min, val)| val <= min + 1e-9);
        let at_max = config
            .max
            .zip(current_val)
            .is_some_and(|(max, val)| val >= max - 1e-9);
        let dec_disabled = self.disabled || at_min;
        let inc_disabled = self.disabled || at_max;

        let border_color = if self.invalid {
            theme.error
        } else if focused && !self.disabled {
            theme.primary
        } else {
            theme.strong_border
        };

        let frame_height = if compact {
            CONTROL_HEIGHT_XS
        } else {
            CONTROL_HEIGHT_SM
        };
        let text_size = if compact {
            FONT_SIZE_XS
        } else {
            TEXT_SIZE_BODY_SM
        };
        let step_btn_size = if self.tight_steppers {
            CONTROL_HEIGHT_XS
        } else {
            frame_height
        } - 4.0;
        let step_icon_size = if compact {
            ICON_SIZE_XS
        } else {
            CONTROL_ICON_SM
        };
        let pad_x = if self.steppers {
            if compact || self.tight_steppers {
                SPACE_3XS
            } else {
                SPACE_SM
            }
        } else {
            SPACE_6XL
        };

        let key_entity = self.entity.clone();
        let key_up_entity = self.entity.clone();
        let up_entity = self.entity.clone();
        let down_entity = self.entity.clone();
        let home_entity = self.entity.clone();
        let end_entity = self.entity.clone();
        let commit_entity = self.entity.clone();
        let cancel_entity = self.entity.clone();
        let disabled = self.disabled;
        let click_focus = field_focus.clone();
        let press_focus = field_focus.clone();
        let press_entity = self.entity.clone();

        let make_step_btn = |suffix: &'static str,
                             icon: &'static str,
                             btn_label: SharedString,
                             is_increment: bool,
                             delta: f64,
                             btn_disabled: bool| {
            let down_entity = self.entity.clone();
            let up_entity = self.entity.clone();
            let up_out_entity = self.entity.clone();
            let click_entity = self.entity.clone();
            let focus_after_down = field_focus.clone();
            let focus_after_click = field_focus.clone();
            let hover_fg = theme.strong;
            let icon_color = if btn_disabled {
                theme.dimmed
            } else {
                theme.text
            };
            div()
                .id((self.id.clone(), suffix))
                .debug_selector(|| format!("{}-{suffix}", self.id))
                .role(Role::Button)
                .aria_label(btn_label.clone())
                .app_tooltip(btn_label, "")
                .when(btn_disabled, |el| {
                    el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(s(step_btn_size))
                .rounded(s(CONTROL_RADIUS - 1.0))
                .text_color(icon_color)
                .when(btn_disabled, |el| el.opacity(OPACITY_DISABLED))
                .when(!btn_disabled, |el| {
                    el.control_states(theme.raised.lifting(hover_fg), false)
                })
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    if btn_disabled {
                        return;
                    }
                    cx.stop_propagation();
                    window.focus(&focus_after_down, cx);
                    down_entity.update(cx, |this, cx| {
                        this.begin_stepper_hold(is_increment, delta, window, cx)
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                    up_entity.update(cx, |this, cx| {
                        this.end_stepper_hold(is_increment, false, cx)
                    });
                })
                .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                    up_out_entity
                        .update(cx, |this, cx| this.end_stepper_hold(is_increment, true, cx));
                })
                .on_click(move |_, window, cx| {
                    if btn_disabled {
                        return;
                    }
                    cx.stop_propagation();
                    let already_handled = click_entity.update(cx, |this, cx| {
                        if this.consumed_click == Some(is_increment) {
                            this.consumed_click = None;
                            this.end_stepper_hold(is_increment, false, cx);
                            true
                        } else {
                            false
                        }
                    });
                    if already_handled {
                        return;
                    }
                    window.focus(&focus_after_click, cx);
                    click_entity.update(cx, |this, cx| this.step_by(delta, window, cx));
                })
                .child(
                    svg()
                        .path(icon)
                        .size(s(step_icon_size))
                        .flex_none()
                        .text_color(icon_color),
                )
        };

        let mut frame = div()
            .id(self.id.clone())
            .debug_selector(|| self.id.to_string())
            .role(Role::SpinButton)
            .aria_label(self.label)
            .when_some(current_val, |el, v| el.aria_numeric_value(v))
            .when_some(config.min, |el, min| el.aria_min_numeric_value(min))
            .when_some(config.max, |el, max| el.aria_max_numeric_value(max))
            .flex()
            .items_center()
            .when_some(self.width, |el, w| el.w(w))
            .when(self.width.is_none(), |el| el.w_full())
            .h(s(frame_height))
            .px(s(pad_x))
            .gap(s(SPACE_3XS))
            .rounded(s(CONTROL_RADIUS))
            .bg(if self.disabled {
                theme.elevated
            } else {
                theme.chrome
            })
            .border_1()
            .border_color(border_color)
            .when(focused && !self.disabled, |el| {
                el.shadow(vec![BoxShadow {
                    color: if self.invalid {
                        theme.error.opacity(0.25)
                    } else {
                        theme.primary.opacity(0.25)
                    },
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: s(FOCUS_RING_WIDTH),
                    inset: false,
                }])
            })
            .when(self.disabled, |el| refuse(el.opacity(OPACITY_DISABLED)))
            .on_click(move |_, window, cx| {
                if !disabled {
                    window.focus(&click_focus, cx);
                }
            })
            // A press beside the field leaves it, also where nothing there takes the focus.
            .on_mouse_down_out(move |_, window, cx| {
                if !disabled
                    && press_focus.is_focused(window)
                    && !press_entity.read(cx).field().read(cx).is_composing()
                {
                    press_entity.update(cx, |this, cx| this.commit(window, cx));
                }
            })
            .capture_action(move |_: &field::Up, window, cx| {
                if disabled || up_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                up_entity.update(cx, |this, cx| {
                    this.step_preview(config.step, Some(window), cx);
                });
            })
            .capture_action(move |_: &field::Down, window, cx| {
                if disabled || down_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                down_entity.update(cx, |this, cx| {
                    this.step_preview(-config.step, Some(window), cx);
                });
            })
            .capture_action(move |_: &field::Home, window, cx| {
                if disabled || home_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                if let Some(min) = config.min {
                    cx.stop_propagation();
                    home_entity.update(cx, |this, cx| this.jump_to(min, window, cx));
                }
            })
            .capture_action(move |_: &field::End, window, cx| {
                if disabled || end_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                if let Some(max) = config.max {
                    cx.stop_propagation();
                    end_entity.update(cx, |this, cx| this.jump_to(max, window, cx));
                }
            })
            .capture_action(move |_: &field::CommitSearch, window, cx| {
                if disabled || commit_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                commit_entity.update(cx, |this, cx| this.commit(window, cx));
            })
            .capture_action(move |_: &field::CancelSearch, window, cx| {
                if disabled || cancel_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                cancel_entity.update(cx, |this, cx| this.revert(window, cx));
            })
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                if disabled
                    || event.keystroke.modifiers.modified()
                    || key_entity.read(cx).field().read(cx).is_composing()
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "pageup" => {
                        cx.stop_propagation();
                        key_entity.update(cx, |this, cx| {
                            this.step_preview(config.step * 10.0, Some(window), cx);
                        });
                    }
                    "pagedown" => {
                        cx.stop_propagation();
                        key_entity.update(cx, |this, cx| {
                            this.step_preview(-config.step * 10.0, Some(window), cx);
                        });
                    }
                    _ => {}
                }
            })
            .capture_key_up(move |event: &KeyUpEvent, _, cx| {
                if matches!(
                    event.keystroke.key.as_str(),
                    "up" | "down" | "pageup" | "pagedown"
                ) {
                    key_up_entity.update(cx, |this, cx| this.flush_step_commit(cx));
                }
            });

        if self.steppers {
            frame = frame.child(make_step_btn(
                "decrement",
                "ph:minus",
                self.decrement_label,
                false,
                -config.step,
                dec_disabled,
            ));
        }

        let area_id = format!("{}-input-area", self.id);
        let input_area = div()
            .debug_selector(move || area_id.clone())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .when(self.steppers, |el| el.justify_center())
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(field),
            )
            .when(is_empty && self.placeholder.is_some(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .when(self.steppers, |el| el.justify_center())
                        .overflow_hidden()
                        .text_size(s(text_size))
                        .text_color(theme.dimmed)
                        .truncate()
                        .child(self.placeholder.unwrap_or_default()),
                )
            });

        frame = frame.child(input_area);

        if let Some(unit) = self.unit_suffix {
            frame = frame.child(
                div()
                    .flex_none()
                    .pr(s(SPACE_3XS))
                    .text_size(s(text_size))
                    .text_color(theme.muted)
                    .whitespace_nowrap()
                    .child(unit),
            );
        }

        if self.steppers {
            frame = frame.child(make_step_btn(
                "increment",
                "ph:plus",
                self.increment_label,
                true,
                config.step,
                inc_disabled,
            ));
        }

        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    #[test]
    fn arabic_and_persian_numbers_keep_decimal_and_digit_rules() {
        assert_eq!(parse_localized_number("١٢٫٥ mm", Some("mm")), Some(12.5));
        assert_eq!(parse_localized_number("−۱٬۲۳۴٫۵", None), Some(-1234.5));
        assert_eq!(parse_localized_number("۱۲٫۳٫۴", None), None);
        assert_eq!(page_digits("۱۲").as_deref(), Some("12"));
        assert_eq!(page_digits("١٢٫٥"), None);
    }

    #[test]
    fn parses_decimal_comma_dot_minus_and_unit_suffix() {
        assert_eq!(parse_localized_number("1,5", None), Some(1.5));
        assert_eq!(parse_localized_number("-2,5", None), Some(-2.5));
        assert_eq!(parse_localized_number("−0,1°", Some("°")), Some(-0.1));
        assert_eq!(parse_localized_number("12 mm", Some("mm")), Some(12.0));
        assert_eq!(parse_localized_number("3.25", None), Some(3.25));
        assert_eq!(parse_localized_number("", None), None);
        assert_eq!(parse_localized_number("abc", None), None);
    }

    #[test]
    fn formats_decimal_separator_and_trims_trailing_zeros() {
        assert_eq!(format_localized_number(1.5, 1, ","), "1,5");
        assert_eq!(format_localized_number(2.0, 1, ","), "2");
        assert_eq!(format_localized_number(-0.0, 1, "."), "0");
        assert_eq!(format_localized_number(1.25, 2, "."), "1.25");
        // Half-away-from-zero rounding from catalog::format_decimal_plain, with no grouping.
        assert_eq!(format_localized_number(1.25, 1, "."), "1.3");
        assert_eq!(format_localized_number(-1.25, 1, ","), "-1,3");
        assert_eq!(format_localized_number(1000.5, 1, ","), "1000,5");
    }

    struct NumberHarness {
        number: Entity<NumberField>,
        committed: Vec<Option<f64>>,
    }

    impl Render for NumberHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().p(px(12.)).w(px(200.)).child(
                number_field(
                    &self.number,
                    "margin-num",
                    "Margin",
                    "Decrease",
                    "Increase",
                    cx,
                )
                .unit_suffix("mm")
                .placeholder("Auto"),
            )
        }
    }

    #[gpui::test]
    fn number_field_steps_parses_decimal_comma_and_never_shifts(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Look {
                decimal: ",",
                ..Look::default()
            });
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(240.), px(100.)), |_, cx| {
            let number = NumberField::new(
                NumberFieldConfig::range(-15.0, 15.0, 0.5).allow_empty(true),
                Some(1.5),
                "Skew",
                cx,
            );
            cx.subscribe(
                &number,
                |this: &mut NumberHarness, _, ev: &NumberCommitted, cx| {
                    this.committed.push(ev.0);
                    cx.notify();
                },
            )
            .detach();
            NumberHarness {
                number,
                committed: Vec::new(),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // German locale formats 1.5 with a decimal comma.
        assert_eq!(
            view.read_with(&cx, |h, cx| h
                .number
                .read(cx)
                .field()
                .read(cx)
                .text()
                .to_owned()),
            "1,5"
        );
        let bounds_before = cx.debug_bounds("margin-num").unwrap();
        let inc = cx.debug_bounds("margin-num-increment").unwrap();
        let dec = cx.debug_bounds("margin-num-decrement").unwrap();

        cx.simulate_click(inc.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(2.0)
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("margin-num").unwrap(), bounds_before);

        cx.simulate_click(dec.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(1.5)
        );

        // Keyboard up/down and end/home respect step and range bounds.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(2.0)
        );

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(15.0)
        );
        assert_eq!(cx.debug_bounds("margin-num").unwrap(), bounds_before);
    }

    #[gpui::test]
    fn numeric_value_and_commit_ignore_ime_preedit(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(280.), px(120.)), |_, cx| {
            let number = NumberField::new(
                NumberFieldConfig::range(10.0, 100.0, 1.0),
                Some(50.0),
                "Crop width",
                cx,
            );
            cx.subscribe(
                &number,
                |this: &mut NumberHarness, _, ev: &NumberCommitted, cx| {
                    this.committed.push(ev.0);
                    cx.notify();
                },
            )
            .detach();
            NumberHarness {
                number,
                committed: Vec::new(),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).number.read(cx).field().clone();
            let focus = field.focus_handle(cx);
            window.focus(&focus, cx);
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(Some(0..2), "75", None, window, cx)
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let number = view.read(cx).number.clone();
            assert!(number.read(cx).field().read(cx).is_composing());
            assert_eq!(number.read(cx).value(), Some(50.0));
            assert_eq!(
                number.update(cx, |number, cx| number.commit_value(cx)),
                None
            );
        });
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.committed.is_empty()));
        cx.update(|window, cx| {
            let field = view.read(cx).number.read(cx).field().clone();
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "", None, window, cx)
            });
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(50.0)
        );
        cx.update(|window, cx| {
            let number = view.read(cx).number.clone();
            let field = number.read(cx).field().clone();
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(Some(0..2), "75", None, window, cx);
                field.unmark_text(window, cx);
            });
            number.update(cx, |number, cx| number.commit(window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(75.0)
        );
        assert_eq!(
            view.read_with(&cx, |h, _| h.committed.clone()),
            vec![Some(75.0)]
        );
    }

    #[gpui::test]
    fn number_field_escape_reverts_out_of_range_draft_blur_skips_unchanged_and_set_config_keeps_focus(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(280.), px(120.)), |_, cx| {
            let number = NumberField::new(
                NumberFieldConfig::range(10.0, 100.0, 1.0),
                Some(50.0),
                "Crop width",
                cx,
            );
            cx.subscribe(
                &number,
                |this: &mut NumberHarness, _, ev: &NumberCommitted, cx| {
                    this.committed.push(ev.0);
                    cx.notify();
                },
            )
            .detach();
            NumberHarness {
                number,
                committed: Vec::new(),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Focus field, simulate typing an out-of-range prefix ("2" when min=10), then Escape.
        cx.update(|window, cx| {
            let field = view.read(cx).number.read(cx).field().clone();
            let fh = field.focus_handle(cx);
            window.focus(&fh, cx);
            field.update(cx, |f, cx| f.sync_text("2", false, Some(window), cx));
        });
        cx.run_until_parked();
        // Out-of-range draft did not overwrite value to 10.
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(50.0)
        );

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h
                .number
                .read(cx)
                .field()
                .read(cx)
                .text()
                .to_owned()),
            "50"
        );
        assert!(view.read_with(&cx, |h, _| h.committed.is_empty()));

        // Blur without changes must not emit NumberCommitted.
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.committed.is_empty()));

        // Focus again and update config in place (e.g. unit switch mm -> in): focus stays and no edit emits.
        cx.update(|window, cx| {
            let number = view.read(cx).number.clone();
            let fh = number.focus_handle(cx);
            window.focus(&fh, cx);
            number.update(cx, |n, cx| {
                n.set_config(
                    NumberFieldConfig::range(0.0, 100.0, 0.05).precision(2),
                    Some(window),
                    cx,
                );
            });
            assert!(fh.is_focused(window));
        });
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.committed.is_empty()));
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(50.0)
        );
    }

    #[gpui::test]
    fn step_from_none_respects_negative_range_bounds(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(240.), px(100.)), |_, cx| {
            let number = NumberField::new(
                NumberFieldConfig::range(-10.0, -2.0, 1.0).allow_empty(true),
                None,
                "Negative range",
                cx,
            );
            NumberHarness {
                number,
                committed: Vec::new(),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        cx.update(|window, cx| {
            let number = view.read(cx).number.clone();
            number.update(cx, |n, cx| n.step_by(1.0, window, cx));
        });
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(-9.0)
        );
    }

    #[gpui::test]
    fn disabled_number_field_refuses_focus_and_text_input(cx: &mut TestAppContext) {
        struct DisabledHarness {
            number: Entity<NumberField>,
        }
        impl Render for DisabledHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().p(px(12.)).w(px(200.)).child(
                    number_field(
                        &self.number,
                        "disabled-num",
                        "Disabled",
                        "Decrease",
                        "Increase",
                        cx,
                    )
                    .access(Access::ReadOnly),
                )
            }
        }
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(240.), px(100.)), |_, cx| DisabledHarness {
            number: NumberField::new(
                NumberFieldConfig::range(0.0, 100.0, 1.0),
                Some(25.0),
                "Disabled",
                cx,
            ),
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let box_bounds = cx.debug_bounds("disabled-num").unwrap();
        cx.simulate_click(box_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(
            !cx.update(|window, cx| view.read(cx).number.focus_handle(cx).is_focused(window)),
            "disabled NumberField must not take focus"
        );
        cx.simulate_keystrokes("9 up");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value()),
            Some(25.0)
        );
    }

    #[gpui::test]
    fn holding_arrow_keys_and_stepper_emits_one_commit_on_release(cx: &mut TestAppContext) {
        struct StepHarness {
            number: Entity<NumberField>,
            changed: Vec<Option<f64>>,
            committed: Vec<Option<f64>>,
        }
        impl Render for StepHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().p(px(12.)).w(px(200.)).child(number_field(
                    &self.number,
                    "hold-num",
                    "Start at",
                    "Decrease",
                    "Increase",
                    cx,
                ))
            }
        }
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(240.), px(100.)), |_, cx| {
            let number = NumberField::new(
                NumberFieldConfig::range(1.0, 100.0, 1.0),
                Some(10.0),
                "Start at",
                cx,
            );
            cx.subscribe(
                &number,
                |this: &mut StepHarness, _, ev: &NumberChanged, cx| {
                    this.changed.push(ev.0);
                    cx.notify();
                },
            )
            .detach();
            cx.subscribe(
                &number,
                |this: &mut StepHarness, _, ev: &NumberCommitted, cx| {
                    this.committed.push(ev.0);
                    cx.notify();
                },
            )
            .detach();
            StepHarness {
                number,
                changed: Vec::new(),
                committed: Vec::new(),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Focus field and hold Up for 3 key repeats before releasing.
        cx.update(|window, cx| {
            let fh = view.read(cx).number.focus_handle(cx);
            window.focus(&fh, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("up up up");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, _| h.changed.clone()),
            vec![Some(11.0), Some(12.0), Some(13.0)]
        );
        assert!(
            view.read_with(&cx, |h, _| h.committed.is_empty()),
            "arrow repeats must not emit NumberCommitted before key release"
        );

        let keystroke = gpui::Keystroke::parse("up").unwrap();
        cx.simulate_event(KeyUpEvent { keystroke });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, _| h.committed.clone()),
            vec![Some(13.0)]
        );

        // Press and hold the increment stepper button past the repeat delay, then release.
        let inc = cx.debug_bounds("hold-num-increment").unwrap();
        cx.simulate_mouse_down(inc.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(530));
        cx.run_until_parked();
        assert!(
            view.read_with(&cx, |h, cx| h.number.read(cx).value().unwrap_or(0.0)
                >= 16.0),
            "holding stepper must keep incrementing live"
        );
        assert_eq!(
            view.read_with(&cx, |h, _| h.committed.len()),
            1,
            "holding stepper must not emit NumberCommitted before mouse release"
        );

        cx.simulate_mouse_up(inc.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let final_val = view.read_with(&cx, |h, cx| h.number.read(cx).value());
        assert_eq!(
            view.read_with(&cx, |h, _| h.committed.clone()),
            vec![Some(13.0), final_val]
        );
    }

    #[gpui::test]
    fn compact_number_field_is_24px_tall_with_12px_text(cx: &mut TestAppContext) {
        struct CompactHarness {
            number: Entity<NumberField>,
        }
        impl Render for CompactHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().p(px(12.)).w(px(160.)).child(
                    number_field(
                        &self.number,
                        "compact-num",
                        "Opening page",
                        "Decrease",
                        "Increase",
                        cx,
                    )
                    .compact(),
                )
            }
        }
        cx.update(|cx| {
            cx.set_global(Look::default());
            crate::field::install(cx);
        });
        let handle = cx.open_window(size(px(200.), px(80.)), |_, cx| CompactHarness {
            number: NumberField::new(
                NumberFieldConfig::range(1.0, 999.0, 1.0),
                Some(1.0),
                "Opening page",
                cx,
            ),
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let bounds = cx.debug_bounds("compact-num").unwrap();
        assert!(
            (f32::from(bounds.size.height) - CONTROL_HEIGHT_XS).abs() < 0.5,
            "expected compact height {CONTROL_HEIGHT_XS}px, got {:?}",
            bounds.size.height
        );
        assert!(
            !view.read_with(&cx, |h, cx| h
                .number
                .read(cx)
                .field()
                .read(cx)
                .needs_inline_number_layout(true, true, 1.0)),
            "inner Field must be configured for compact 12px typography"
        );
    }
}
