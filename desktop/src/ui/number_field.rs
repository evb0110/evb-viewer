#![allow(dead_code)] // Shared UI primitive for Tracks D, H, J, and K.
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

use super::tokens::{
    CONTROL_HEIGHT_SM, CONTROL_HEIGHT_XS, CONTROL_ICON_SM, CONTROL_RADIUS, FOCUS_RING_WIDTH,
    ICON_SIZE_XS, OPACITY_DISABLED, SPACE_3XS, SPACE_6XL, SPACE_SM, TEXT_SIZE_BODY_SM,
};
use crate::{
    field::Field,
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    App, AppContext as _, BoxShadow, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels,
    RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div,
    point, prelude::FluentBuilder, px, svg,
};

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

    fn clamp_and_round(self, value: f64) -> f64 {
        let mut clamped = value;
        if let Some(min) = self.min {
            clamped = clamped.max(min);
        }
        if let Some(max) = self.max {
            clamped = clamped.min(max);
        }
        let factor = 10_f64.powi(i32::from(self.effective_precision()));
        let rounded = (clamped * factor).round() / factor;
        if rounded == 0.0 { 0.0 } else { rounded }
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
        .filter(|c| !matches!(c, ' ' | '\u{00a0}' | '\u{202f}'))
        .map(|c| match c {
            ',' => '.',
            '\u{2212}' => '-',
            other => other,
        })
        .collect();
    let parsed = cleaned.parse::<f64>().ok()?;
    parsed
        .is_finite()
        .then_some(if parsed == 0.0 { 0.0 } else { parsed })
}

/// Formats `value` using `decimal_sep` (`"."` or `","`), trimming redundant trailing zeros.
pub fn format_localized_number(value: f64, precision: u8, decimal_sep: &str) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    let prec = usize::from(precision.min(6));
    let raw = format!("{value:.prec$}");
    let trimmed = if prec > 0 {
        let t = raw.trim_end_matches('0');
        t.strip_suffix('.').unwrap_or(t)
    } else {
        raw.as_str()
    };
    if decimal_sep == "." {
        trimmed.to_owned()
    } else {
        trimmed.replace('.', decimal_sep)
    }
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

/// Emitted when a numeric edit commits (stepper click, arrow key, Enter, or blur).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberCommitted(pub Option<f64>);

/// Owned numeric stepper state built on Next's native [`Field`].
pub struct NumberField {
    field: Entity<Field>,
    config: NumberFieldConfig,
    value: Option<f64>,
    last_text: String,
    unit_suffix: Option<String>,
    _observe: Subscription,
}

impl EventEmitter<NumberChanged> for NumberField {}
impl EventEmitter<NumberCommitted> for NumberField {}

impl Focusable for NumberField {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

fn active_decimal_separator(cx: &App) -> &'static str {
    cx.try_global::<Settings>()
        .map_or(".", |settings| settings.active.strings.decimal_separator())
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
        let sep = active_decimal_separator(cx);
        let text = value
            .map(|v| format_localized_number(v, config.effective_precision(), sep))
            .unwrap_or_default();
        cx.new(|cx| {
            let field = cx.new(|cx| Field::inline_number(&text, label, true, cx));
            let observe = cx.observe(&field, |this: &mut Self, field, cx| {
                let next_text = field.read(cx).text().to_owned();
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
                {
                    let clamped = this.config.clamp_and_round(parsed);
                    if this.value != Some(clamped) {
                        this.value = Some(clamped);
                        cx.emit(NumberChanged(Some(clamped)));
                    }
                }
                cx.notify();
            });
            Self {
                field,
                config,
                value,
                last_text: text,
                unit_suffix: None,
                _observe: observe,
            }
        })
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

    /// Programmatically syncs the value without emitting events.
    pub fn set_value(
        &mut self,
        value: Option<f64>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let clamped = value.map(|v| self.config.clamp_and_round(v));
        let sep = active_decimal_separator(cx);
        let formatted = clamped
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        self.value = clamped;
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, window, cx)
        });
        cx.notify();
    }

    /// Steps the current value by `delta` (clamped and rounded), emitting both
    /// [`NumberChanged`] and [`NumberCommitted`].
    pub fn step_by(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        let base = self
            .value
            .or_else(|| {
                parse_localized_number(self.field.read(cx).text(), self.unit_suffix.as_deref())
            })
            .unwrap_or_else(|| self.config.min.unwrap_or(0.0).max(0.0));
        let next = self.config.clamp_and_round(base + delta);
        let sep = active_decimal_separator(cx);
        let formatted = format_localized_number(next, self.config.effective_precision(), sep);
        let changed = self.value != Some(next);
        self.value = Some(next);
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
        if changed {
            cx.emit(NumberChanged(Some(next)));
        }
        cx.emit(NumberCommitted(Some(next)));
        cx.notify();
    }

    /// Jumps to `target` (e.g. Home -> min, End -> max) and commits.
    pub fn jump_to(&mut self, target: f64, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.config.clamp_and_round(target);
        let sep = active_decimal_separator(cx);
        let formatted = format_localized_number(next, self.config.effective_precision(), sep);
        let changed = self.value != Some(next);
        self.value = Some(next);
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
        if changed {
            cx.emit(NumberChanged(Some(next)));
        }
        cx.emit(NumberCommitted(Some(next)));
        cx.notify();
    }

    /// Parses and clamps the current input text, normalizes its display formatting,
    /// and emits [`NumberCommitted`]. Invalid non-empty text reverts to the last valid value.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.field.read(cx).text().to_owned();
        let next = if raw.trim().is_empty() {
            if self.config.allow_empty {
                None
            } else {
                self.value
            }
        } else if let Some(parsed) = parse_localized_number(&raw, self.unit_suffix.as_deref()) {
            Some(self.config.clamp_and_round(parsed))
        } else {
            self.value
        };
        let sep = active_decimal_separator(cx);
        let formatted = next
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        let changed = self.value != next;
        self.value = next;
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
        if changed {
            cx.emit(NumberChanged(next));
        }
        cx.emit(NumberCommitted(next));
        cx.notify();
    }

    /// Reverts uncommitted edits back to the last valid value.
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sep = active_decimal_separator(cx);
        let formatted = self
            .value
            .map(|v| format_localized_number(v, self.config.effective_precision(), sep))
            .unwrap_or_default();
        self.last_text = formatted.clone();
        self.field.update(cx, |field, cx| {
            field.sync_text(&formatted, false, Some(window), cx);
        });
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
        decrement_disabled: false,
        increment_disabled: false,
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
    decrement_disabled: bool,
    increment_disabled: bool,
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

    pub fn steppers(mut self, show: bool) -> Self {
        self.steppers = show;
        self
    }

    pub fn decrement_disabled(mut self, disabled: bool) -> Self {
        self.decrement_disabled = disabled;
        self
    }

    pub fn increment_disabled(mut self, disabled: bool) -> Self {
        self.increment_disabled = disabled;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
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
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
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
        let field_focus = field.focus_handle(cx);
        let focused = field_focus.is_focused(window);
        let is_empty = field.read(cx).text().is_empty();

        // Track focus transitions to commit on blur.
        let was_focused = window.use_keyed_state((self.id.clone(), "blur-track"), cx, |_, _| false);
        let prev_focused = *was_focused.read(cx);
        if prev_focused != focused {
            was_focused.update(cx, |flag, _| *flag = focused);
            if prev_focused && !focused && !self.disabled {
                let commit_entity = self.entity.clone();
                let window_handle = window.window_handle();
                cx.defer(move |cx| {
                    let _ = window_handle.update(cx, |_, window, cx| {
                        commit_entity.update(cx, |this, cx| this.commit(window, cx));
                    });
                });
            }
        }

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
        let dec_disabled = self.disabled || self.decrement_disabled || at_min;
        let inc_disabled = self.disabled || self.increment_disabled || at_max;

        let border_color = if self.invalid {
            theme.error
        } else if focused && !self.disabled {
            theme.primary
        } else {
            theme.strong_border
        };

        let compact = self.density == NumberDensity::Compact;
        let step_btn_size = if compact {
            CONTROL_HEIGHT_XS
        } else {
            CONTROL_HEIGHT_SM - 4.0
        };
        let step_icon_size = if compact {
            ICON_SIZE_XS
        } else {
            CONTROL_ICON_SM
        };
        let pad_x = if self.steppers {
            if compact { SPACE_3XS } else { SPACE_SM }
        } else {
            SPACE_6XL
        };

        let key_entity = self.entity.clone();
        let up_entity = self.entity.clone();
        let down_entity = self.entity.clone();
        let home_entity = self.entity.clone();
        let end_entity = self.entity.clone();
        let commit_entity = self.entity.clone();
        let cancel_entity = self.entity.clone();
        let disabled = self.disabled;
        let click_focus = field_focus.clone();

        let make_step_btn = |suffix: &'static str,
                             icon: &'static str,
                             btn_label: SharedString,
                             delta: f64,
                             btn_disabled: bool| {
            let step_entity = self.entity.clone();
            let focus_after = field_focus.clone();
            let hover_fg = theme.strong;
            let hover_bg = theme.hover;
            div()
                .id((self.id.clone(), suffix))
                .debug_selector(|| format!("{}-{suffix}", self.id))
                .role(Role::Button)
                .aria_label(btn_label)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(s(step_btn_size))
                .rounded(s(CONTROL_RADIUS - 1.0))
                .text_color(if btn_disabled {
                    theme.dimmed
                } else {
                    theme.text
                })
                .when(btn_disabled, |el| el.opacity(OPACITY_DISABLED))
                .when(!btn_disabled, |el| {
                    el.cursor_pointer()
                        .hover(move |st| st.bg(hover_bg).text_color(hover_fg))
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| {
                    if btn_disabled {
                        return;
                    }
                    cx.stop_propagation();
                    window.focus(&focus_after, cx);
                    step_entity.update(cx, |this, cx| this.step_by(delta, window, cx));
                })
                .child(svg().path(icon).size(s(step_icon_size)).flex_none())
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
            .h(s(CONTROL_HEIGHT_SM))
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
            .when(self.disabled, |el| el.opacity(OPACITY_DISABLED))
            .on_click(move |_, window, cx| {
                if !disabled {
                    window.focus(&click_focus, cx);
                }
            })
            .capture_action(move |_: &crate::field::Up, window, cx| {
                if disabled || up_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                up_entity.update(cx, |this, cx| this.step_by(config.step, window, cx));
            })
            .capture_action(move |_: &crate::field::Down, window, cx| {
                if disabled || down_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                down_entity.update(cx, |this, cx| this.step_by(-config.step, window, cx));
            })
            .capture_action(move |_: &crate::field::Home, window, cx| {
                if disabled || home_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                if let Some(min) = config.min {
                    cx.stop_propagation();
                    home_entity.update(cx, |this, cx| this.jump_to(min, window, cx));
                }
            })
            .capture_action(move |_: &crate::field::End, window, cx| {
                if disabled || end_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                if let Some(max) = config.max {
                    cx.stop_propagation();
                    end_entity.update(cx, |this, cx| this.jump_to(max, window, cx));
                }
            })
            .capture_action(move |_: &crate::field::CommitSearch, window, cx| {
                if disabled || commit_entity.read(cx).field().read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                commit_entity.update(cx, |this, cx| this.commit(window, cx));
            })
            .capture_action(move |_: &crate::field::CancelSearch, window, cx| {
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
                        key_entity
                            .update(cx, |this, cx| this.step_by(config.step * 10.0, window, cx));
                    }
                    "pagedown" => {
                        cx.stop_propagation();
                        key_entity
                            .update(cx, |this, cx| this.step_by(-config.step * 10.0, window, cx));
                    }
                    _ => {}
                }
            });

        if self.steppers {
            frame = frame.child(make_step_btn(
                "decrement",
                "ph:minus",
                self.decrement_label,
                -config.step,
                dec_disabled,
            ));
        }

        let input_area = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(div().flex_1().min_w_0().child(field))
            .when(is_empty && self.placeholder.is_some(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .text_size(s(TEXT_SIZE_BODY_SM))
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
                    .text_size(s(TEXT_SIZE_BODY_SM))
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
    use crate::shell::catalog::language;
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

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
            let mut settings = Settings::load(None);
            settings.active.strings = crate::shell::catalog::Strings::new(language("de"));
            cx.set_global(settings);
            crate::field::install(cx);
            crate::ui::install(cx);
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
}
