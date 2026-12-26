//! A colour picker for arbitrary `#rrggbb` annotation colours built on Next's
//! own [`Field`] (`desktop/src/field.rs`), [`crate::ui::Slider`] HSL controls,
//! and a curated palette swatch grid (D35: one owner per text-field mechanism,
//! avoiding `gpui_component::input` and its Windows `NativeMenu` / GDI+ dependency).
//!
//! Feature code keeps an `Entity<ColorPicker>`, renders it with [`color_picker`]
//! using localized [`ColorPickerLabels`], and subscribes to [`ColorChanged`] for
//! live preview updates, [`ColorCommitted`] for the single undoable commit, and
//! [`ColorCancelled`] for Escape / Cancel dismissal.

use super::swatch;
use crate::field::{CancelSearch, CommitSearch, Field};
use crate::ui::slider::{Slider, SliderChanged, SliderRange, slider_over_track};
use crate::ui::tokens::{
    ANNOTATION_COLOR_CONTROL_SIZE, CONTROL_RADIUS, RADIUS_SM, SPACE_2XL, SPACE_3XS, SPACE_SM,
    SPACE_XL, SPACE_XS,
};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement as _, Pixels, Point, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, hsla,
    linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;

/// Live `#rrggbb` preview update while typing a valid hex colour, hovering a
/// palette swatch, or dragging an HSL slider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorChanged(pub String);

/// Single undoable commit of a lowercase `#rrggbb` colour (swatch activation,
/// valid hex Enter/Apply/blur, or slider release).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorCommitted(pub String);

/// Dismissal without committing (Escape or Cancel button).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorCancelled;

/// Localized labels supplied by the caller (no library `rust-i18n` strings).
#[derive(Clone, Debug)]
pub struct ColorPickerLabels {
    pub label: SharedString,
    pub apply: SharedString,
    pub cancel: SharedString,
}

const UNIT_RANGE: SliderRange = SliderRange {
    min: 0.0,
    max: 1.0,
    step: 0.01,
};

/// Parses a strict `#rrggbb` string (leading `#` + 6 hex digits) into lowercase `#rrggbb`.
pub fn normalize_rrggbb(raw: &str) -> Option<String> {
    crate::shell::settings::normalize_hex_color_opt(raw)
}

fn parse_rrggbb(raw: &str) -> Option<Hsla> {
    let normalized = normalize_rrggbb(raw)?;
    let hex = &normalized[1..];
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f32 / 255.0;
    Some(Rgba { r, g, b, a: 1.0 }.into())
}

fn format_rrggbb(color: Hsla) -> String {
    let rgba = Rgba::from(Hsla { a: 1.0, ..color });
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", ch(rgba.r), ch(rgba.g), ch(rgba.b))
}

/// Curated 9-column × 6-shade HSL palette (neutral gray scale + 8 spectral hues
/// across 6 lightness stops; every swatch emits a `#rrggbb` value).
fn palette_rows() -> Vec<Vec<Hsla>> {
    const LIGHTNESS: [f32; 6] = [0.18, 0.32, 0.46, 0.58, 0.72, 0.88];
    const HUES: [Option<f32>; 9] = [
        None,                // neutral
        Some(0.0 / 360.0),   // red
        Some(28.0 / 360.0),  // orange
        Some(48.0 / 360.0),  // yellow
        Some(142.0 / 360.0), // green
        Some(188.0 / 360.0), // cyan
        Some(217.0 / 360.0), // blue
        Some(262.0 / 360.0), // purple
        Some(330.0 / 360.0), // pink
    ];
    HUES.into_iter()
        .map(|hue| {
            LIGHTNESS
                .into_iter()
                .map(|l| match hue {
                    None => hsla(0.0, 0.0, l, 1.0),
                    Some(h) => hsla(h, 0.82, l, 1.0),
                })
                .collect()
        })
        .collect()
}

pub struct ColorPicker {
    focus: FocusHandle,
    hex_field: Entity<Field>,
    hue: Entity<Slider>,
    saturation: Entity<Slider>,
    lightness: Entity<Slider>,
    value: Option<String>,
    preview: Option<String>,
    invalid: bool,
    cancelled: bool,
    syncing_field: bool,
    initial_pointer: Point<Pixels>,
    pointer_moved: bool,
    /// The swatch under the pointer. Only the preview square shows it: it is no choice.
    hovered: Option<String>,
    /// Currently highlighted `(col, row)` in the swatch grid for keyboard navigation.
    swatch_cursor: Option<(usize, usize)>,
    /// The arrow keys placed the cursor, so it shows the keyboard's ring.
    cursor_by_key: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ColorChanged> for ColorPicker {}
impl EventEmitter<ColorCommitted> for ColorPicker {}
impl EventEmitter<ColorCancelled> for ColorPicker {}

impl Focusable for ColorPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ColorPicker {
    pub fn new(initial: Option<&str>, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let initial_hex = initial.and_then(normalize_rrggbb);
        let initial_hsla = initial_hex
            .as_deref()
            .and_then(parse_rrggbb)
            .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 1.0));
        cx.new(|cx| {
            // Tab reaches the swatch grid here. The sliders keep the arrow keys for themselves.
            let focus = cx.focus_handle().tab_stop(true);
            let hex_field =
                cx.new(|cx| Field::hex(initial_hex.as_deref().unwrap_or(""), "#rrggbb".into(), cx));
            let hue = Slider::new(UNIT_RANGE, initial_hsla.h, cx);
            let saturation = Slider::new(UNIT_RANGE, initial_hsla.s, cx);
            let lightness = Slider::new(UNIT_RANGE, initial_hsla.l, cx);

            let hex_focus = hex_field.focus_handle(cx);
            let mut subscriptions = vec![
                cx.observe_in(&hex_field, window, |this: &mut Self, field, window, cx| {
                    if this.syncing_field {
                        return;
                    }
                    let text = field.read(cx).text().to_owned();
                    if let Some(hex) = normalize_rrggbb(&text) {
                        this.invalid = false;
                        if this.preview.as_deref() != Some(hex.as_str()) {
                            this.show(Some(hex.clone()));
                            if let Some(color) = parse_rrggbb(&hex) {
                                this.sync_sliders(color, window, cx);
                            }
                            cx.emit(ColorChanged(hex));
                        }
                        cx.notify();
                    } else if this.invalid && text.is_empty() {
                        this.invalid = false;
                        cx.notify();
                    }
                }),
                cx.on_blur(&hex_focus, window, |this: &mut Self, window, cx| {
                    // A press on a slider takes the focus, and the choice is not made yet.
                    if !this.focus.contains_focused(window, cx) {
                        this.commit_if_editing(window, cx);
                    }
                }),
            ];

            // Letting go of a slider chooses nothing yet: the other two may still follow. Done, Enter
            // or closing the picker takes what the hex field holds.
            for slider in [&hue, &saturation, &lightness] {
                subscriptions.push(cx.subscribe_in(
                    slider,
                    window,
                    |this: &mut Self, _, _: &SliderChanged, window, cx| {
                        let color = this.read_hsl_color(cx);
                        let hex = format_rrggbb(color);
                        this.invalid = false;
                        this.show(Some(hex.clone()));
                        this.sync_hex_field(&hex, window, cx);
                        cx.emit(ColorChanged(hex));
                        cx.notify();
                    },
                ));
            }

            Self {
                focus,
                hex_field,
                hue,
                saturation,
                lightness,
                value: initial_hex.clone(),
                preview: initial_hex,
                invalid: false,
                cancelled: false,
                syncing_field: false,
                initial_pointer: window.mouse_position(),
                pointer_moved: false,
                hovered: None,
                swatch_cursor: None,
                cursor_by_key: false,
                _subscriptions: subscriptions,
            }
        })
    }

    /// The currently previewed lowercase `#rrggbb` value.
    pub fn preview(&self) -> Option<&str> {
        self.hovered.as_deref().or(self.chosen())
    }

    /// The colour of the hex field and the sliders, chosen or not yet.
    fn chosen(&self) -> Option<&str> {
        self.preview.as_deref().or(self.value.as_deref())
    }

    fn show(&mut self, hex: Option<String>) {
        self.preview = hex;
        self.hovered = None;
    }

    /// Commits a valid edited `#rrggbb` value when focus leaves the hex input.
    fn commit_if_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hex) = self.commit_value(window, cx) {
            cx.emit(ColorCommitted(hex));
        }
    }

    /// The new colour [`Self::commit_value`] would return now.
    pub fn typed(&self, cx: &App) -> Option<String> {
        if self.cancelled || self.hex_field.read(cx).is_composing() {
            return None;
        }
        normalize_rrggbb(self.hex_field.read(cx).text())
            .filter(|hex| self.value.as_deref() != Some(hex.as_str()))
    }

    /// Commits a valid edited `#rrggbb` value at once, without a queued [`ColorCommitted`], and
    /// returns it when it is new. Like [`super::NumberField::commit_value`], for a caller that
    /// closes the picker or starts an action right after it.
    pub fn commit_value(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let hex = self.typed(cx)?;
        let color = parse_rrggbb(&hex)?;
        self.settle_color(color, &hex, window, cx);
        Some(hex)
    }

    /// Focuses the `#rrggbb` text field and selects its current contents so typing
    /// replaces it immediately.
    pub fn focus_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancelled = false;
        let focus = self.hex_field.focus_handle(cx);
        window.focus(&focus, cx);
        self.hex_field.update(cx, |field, cx| {
            field.select_everything(window, cx);
        });
    }

    /// Attempts to commit the current hex input; returns `true` on valid `#rrggbb`.
    pub fn commit_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let raw = self.hex_field.read(cx).text().to_owned();
        let Some(hex) = normalize_rrggbb(&raw) else {
            self.invalid = true;
            self.hex_field
                .update(cx, |field, cx| field.select_everything(window, cx));
            cx.notify();
            return false;
        };
        let color = parse_rrggbb(&hex).expect("normalized #rrggbb parses");
        self.commit_color(color, hex, window, cx);
        true
    }

    /// Dismisses without committing, restoring preview state to the baseline value.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.cancelled = true;
        self.invalid = false;
        self.show(self.value.clone());
        cx.emit(ColorCancelled);
        cx.notify();
    }

    fn sync_hex_field(&mut self, hex: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.hex_field.read(cx).text() == hex {
            return;
        }
        self.syncing_field = true;
        self.hex_field
            .update(cx, |field, cx| field.set_text(hex, window, cx));
        self.syncing_field = false;
    }

    fn sync_sliders(&self, color: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        self.hue
            .update(cx, |slider, cx| slider.set_value(color.h, window, cx));
        self.saturation
            .update(cx, |slider, cx| slider.set_value(color.s, window, cx));
        self.lightness
            .update(cx, |slider, cx| slider.set_value(color.l, window, cx));
    }

    fn commit_color(
        &mut self,
        color: Hsla,
        hex: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settle_color(color, &hex, window, cx);
        cx.emit(ColorCommitted(hex));
    }

    fn settle_color(
        &mut self,
        color: Hsla,
        hex: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancelled = false;
        self.invalid = false;
        self.value = Some(hex.to_owned());
        self.show(Some(hex.to_owned()));
        self.sync_sliders(color, window, cx);
        self.sync_hex_field(hex, window, cx);
        cx.emit(ColorChanged(hex.to_owned()));
        cx.notify();
    }

    fn hover_swatch(&mut self, color: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pointer_moved {
            if window.mouse_position() == self.initial_pointer {
                return;
            }
            self.pointer_moved = true;
        }
        self.cursor_by_key = false;
        let hex = format_rrggbb(color);
        self.hovered = Some(hex.clone());
        cx.emit(ColorChanged(hex));
        cx.notify();
    }

    /// The pointer left the swatch of `color`. It may be on the next one already.
    fn leave_swatch(&mut self, color: Hsla, cx: &mut Context<Self>) {
        if self.hovered == Some(format_rrggbb(color)) {
            self.hovered = None;
            if let Some(hex) = self.chosen() {
                cx.emit(ColorChanged(hex.to_owned()));
            }
            cx.notify();
        }
    }

    fn preview_swatch(&mut self, color: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        let hex = format_rrggbb(color);
        if self.preview.as_deref() == Some(hex.as_str()) {
            return;
        }
        self.invalid = false;
        self.show(Some(hex.clone()));
        self.sync_sliders(color, window, cx);
        self.sync_hex_field(&hex, window, cx);
        cx.emit(ColorChanged(hex));
        cx.notify();
    }

    fn read_hsl_color(&self, cx: &App) -> Hsla {
        hsla(
            self.hue.read(cx).value(cx),
            self.saturation.read(cx).value(cx),
            self.lightness.read(cx).value(cx),
            1.0,
        )
    }

    fn step_swatch(&mut self, dx: isize, dy: isize, window: &mut Window, cx: &mut Context<Self>) {
        let rows = palette_rows();
        if rows.is_empty() || rows[0].is_empty() {
            return;
        }
        let cols = rows.len() as isize;
        let depth = rows[0].len() as isize;
        let (col, row) = self.swatch_cursor.unwrap_or((0, 0));
        let next_col = (col as isize + dx).rem_euclid(cols) as usize;
        let next_row = (row as isize + dy).rem_euclid(depth) as usize;
        self.swatch_cursor = Some((next_col, next_row));
        self.cursor_by_key = true;
        let color = rows[next_col][next_row];
        self.preview_swatch(color, window, cx);
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let on_grid = self.focus.is_focused(window);
        match event.keystroke.key.as_str() {
            "escape" if !m.shift => {
                cx.stop_propagation();
                self.cancel(cx);
            }
            "left" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(-1, 0, window, cx);
            }
            "right" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(1, 0, window, cx);
            }
            "up" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(0, -1, window, cx);
            }
            "down" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(0, 1, window, cx);
            }
            // A slider has no use for Enter: there it takes the colour, as in the hex field.
            "enter" if !on_grid && !self.hex_field.focus_handle(cx).is_focused(window) => {
                cx.stop_propagation();
                self.commit_hex_input(window, cx);
            }
            "enter" | "space" if on_grid => {
                if let Some((col, row)) = self.swatch_cursor {
                    let rows = palette_rows();
                    if let Some(color) = rows.get(col).and_then(|r| r.get(row)).copied() {
                        cx.stop_propagation();
                        let hex = format_rrggbb(color);
                        self.commit_color(color, hex, window, cx);
                    }
                }
            }
            _ => {}
        }
    }
}

fn slider_track(stops: Vec<Hsla>, border: Hsla) -> impl IntoElement {
    let segments = stops.windows(2).map(|pair| {
        div().flex_1().h_full().bg(linear_gradient(
            90.0,
            linear_color_stop(pair[0], 0.0),
            linear_color_stop(pair[1], 1.0),
        ))
    });
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(SPACE_2XL))
        .flex()
        .overflow_hidden()
        .rounded_full()
        .border_1()
        .border_color(border)
        .children(segments)
}

fn hsl_slider_row(
    tag: &'static str,
    slider: &Entity<Slider>,
    stops: Vec<Hsla>,
    readout: String,
    label: SharedString,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let border = theme.border;
    let thumb = theme.foreground;

    div()
        .flex()
        .items_center()
        .gap(px(SPACE_XL))
        .child(div().w(px(14.0)).text_xs().text_color(muted).child(tag))
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .flex_1()
                .h(px(ANNOTATION_COLOR_CONTROL_SIZE))
                .child(slider_track(stops, border))
                .child(slider_over_track(slider, label, thumb, cx)),
        )
        .child(
            div()
                .debug_selector({
                    let readout = readout.clone();
                    move || format!("color-picker-readout-{tag}:{readout}")
                })
                .w(px(42.0))
                .text_xs()
                .text_color(muted)
                .child(readout),
        )
}

fn format_percent_readout(fraction: f32, cx: &App) -> String {
    let percent = (fraction * 100.0).round() as i64;
    if let Some(settings) = cx.try_global::<crate::shell::settings::Settings>() {
        settings.active.strings.format_percent(percent)
    } else {
        crate::shell::catalog::Strings::default().format_percent(percent)
    }
}

fn hsl_readouts(color: Hsla, cx: &App) -> (String, String, String) {
    (
        format!("{:.0}°", color.h * 360.0),
        format_percent_readout(color.s, cx),
        format_percent_readout(color.l, cx),
    )
}

/// Renders the `#rrggbb` colour picker panel with live preview, Next's hex field,
/// palette swatch grid, `ui::Slider` HSL sliders, and caller-supplied localized actions.
pub fn color_picker(
    picker: &Entity<ColorPicker>,
    labels: ColorPickerLabels,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border = theme.border;
    let danger = theme.danger;
    let hover_bg = theme.accent;
    let selected_bg = theme.list_active;
    let popover_bg = theme.popover;

    let read = picker.read(cx);
    let focus = read.focus.clone();
    let invalid = read.invalid;
    let preview_hex = read.chosen().map(str::to_owned);
    let preview_hsla = preview_hex
        .as_deref()
        .and_then(parse_rrggbb)
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 1.0));
    let square = read.preview().and_then(parse_rrggbb);
    let swatch_cursor = read.swatch_cursor;
    let key_cursor = swatch_cursor.filter(|_| read.cursor_by_key);
    let swatch_theme = crate::shell::theme::Theme::new(cx.theme().mode.is_dark());
    let hex_field = read.hex_field.clone();
    let hue = read.hue.clone();
    let saturation = read.saturation.clone();
    let lightness = read.lightness.clone();

    let rows = palette_rows();
    let depth = rows.first().map_or(0, Vec::len);

    let hue_stops: Vec<Hsla> = (0..25)
        .map(|i| hsla(i as f32 / 24.0, 1.0, 0.5, 1.0))
        .collect();
    let sat_stops = vec![
        hsla(preview_hsla.h, 0.0, preview_hsla.l, 1.0),
        hsla(preview_hsla.h, 1.0, preview_hsla.l, 1.0),
    ];
    let lit_stops: Vec<Hsla> = (0..13)
        .map(|i| hsla(preview_hsla.h, preview_hsla.s, i as f32 / 12.0, 1.0))
        .collect();

    let picker_key = picker.clone();
    let picker_commit = picker.clone();
    let picker_cancel_action = picker.clone();
    let picker_cancel = picker.clone();
    let picker_apply = picker.clone();

    let mut grid = div().flex().flex_col().gap(px(SPACE_XS));
    for row_ix in 0..depth {
        let mut line = div().flex().items_center().gap(px(SPACE_XS));
        for (col_ix, scale) in rows.iter().enumerate() {
            let color = scale[row_ix];
            let hex = format_rrggbb(color);
            let chosen = preview_hex.as_deref() == Some(hex.as_str());
            let highlighted = key_cursor == Some((col_ix, row_ix));
            let picker_click = picker.clone();
            let hex_click = hex.clone();
            let picker_hover = picker.clone();
            let id = SharedString::from(format!("color-picker-swatch-{col_ix}-{row_ix}"));
            line = line.child(
                swatch::swatch(id, Some(color), chosen, px(18.0), swatch_theme)
                    .debug_selector(move || format!("color-picker-swatch-{col_ix}-{row_ix}"))
                    .role(Role::RadioButton)
                    .aria_label(SharedString::from(format!("{} {hex}", labels.label)))
                    .aria_selected(chosen)
                    .when(swatch_cursor == Some((col_ix, row_ix)), |swatch| {
                        swatch.aria_active_descendant()
                    })
                    .when(highlighted, |el| {
                        el.shadow(swatch::focus_ring(swatch_theme))
                    })
                    .rounded(px(RADIUS_SM))
                    .on_hover(move |entered, window, cx| {
                        picker_hover.update(cx, |p, cx| {
                            if *entered {
                                p.hover_swatch(color, window, cx);
                            } else {
                                p.leave_swatch(color, cx);
                            }
                        });
                    })
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default();
                    })
                    .on_click(move |_: &ClickEvent, window, cx| {
                        picker_click.update(cx, |p, cx| {
                            p.swatch_cursor = Some((col_ix, row_ix));
                            p.cursor_by_key = false;
                            p.commit_color(color, hex_click.clone(), window, cx);
                        });
                    }),
            );
        }
        grid = grid.child(line);
    }

    let (hue_readout, sat_readout, lit_readout) = hsl_readouts(preview_hsla, cx);

    let picker_move = picker.clone();
    div()
        .id("ui-color-picker")
        .role(Role::Group)
        .aria_label(labels.label.clone())
        .track_focus(&focus)
        .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
            picker_move.update(cx, |p, _| {
                if !p.pointer_moved && event.position != p.initial_pointer {
                    p.pointer_moved = true;
                }
            });
        })
        .on_action(move |_: &CommitSearch, window, cx| {
            picker_commit.update(cx, |p, cx| {
                p.commit_hex_input(window, cx);
            });
        })
        .on_action(move |_: &CancelSearch, _, cx| {
            picker_cancel_action.update(cx, |p, cx| p.cancel(cx));
        })
        .capture_key_down(move |event: &KeyDownEvent, window, cx| {
            picker_key.update(cx, |p, cx| p.handle_key(event, window, cx));
        })
        .flex()
        .flex_col()
        .gap(px(SPACE_XL))
        .p(px(SPACE_XL))
        .rounded(px(CONTROL_RADIUS))
        .bg(popover_bg)
        .border_1()
        .border_color(border)
        .text_color(fg)
        .text_sm()
        // Top row: label, swatch preview, #rrggbb field, Cancel, Apply
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(SPACE_XL))
                .child(div().text_color(muted).child(labels.label.clone()))
                .child(
                    div()
                        .size(px(ANNOTATION_COLOR_CONTROL_SIZE))
                        .flex_none()
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(if invalid { danger } else { border })
                        .when_some(square, |s, color| s.bg(color)),
                )
                .child(
                    div()
                        .rounded(px(CONTROL_RADIUS))
                        .border_1()
                        .border_color(if invalid {
                            danger
                        } else {
                            gpui::transparent_black()
                        })
                        .child(hex_field),
                )
                .child(
                    div()
                        .id("color-picker-cancel")
                        .debug_selector(|| "color-picker-cancel".into())
                        .role(Role::Button)
                        .aria_label(labels.cancel.clone())
                        .rounded(px(CONTROL_RADIUS))
                        .px(px(SPACE_XL))
                        .py(px(SPACE_SM))
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                            window.prevent_default();
                        })
                        .on_click(move |_: &ClickEvent, _, cx| {
                            picker_cancel.update(cx, |p, cx| p.cancel(cx));
                        })
                        .child(labels.cancel.clone()),
                )
                .child(
                    div()
                        .id("color-picker-apply")
                        .role(Role::Button)
                        .aria_label(labels.apply.clone())
                        .rounded(px(CONTROL_RADIUS))
                        .px(px(SPACE_XL))
                        .py(px(SPACE_SM))
                        .bg(selected_bg)
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                            window.prevent_default();
                        })
                        .on_click(move |_: &ClickEvent, window, cx| {
                            picker_apply.update(cx, |p, cx| {
                                p.commit_hex_input(window, cx);
                            });
                        })
                        .child(labels.apply.clone()),
                ),
        )
        // Palette swatch grid
        .child(grid)
        // Compact HSL sliders on ui::Slider
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(SPACE_3XS))
                .child(hsl_slider_row(
                    "H",
                    &hue,
                    hue_stops,
                    hue_readout,
                    SharedString::from(format!("{} H", labels.label)),
                    cx,
                ))
                .child(hsl_slider_row(
                    "S",
                    &saturation,
                    sat_stops,
                    sat_readout,
                    SharedString::from(format!("{} S", labels.label)),
                    cx,
                ))
                .child(hsl_slider_row(
                    "L",
                    &lightness,
                    lit_stops,
                    lit_readout,
                    SharedString::from(format!("{} L", labels.label)),
                    cx,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{TestAppContext, VisualTestContext};
    use std::{cell::RefCell, rc::Rc};

    struct Host {
        picker: Entity<ColorPicker>,
        other_focus: FocusHandle,
        show: bool,
    }

    impl gpui::Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    div()
                        .id("other-focus-target")
                        .track_focus(&self.other_focus),
                )
                .when(self.show, |el| {
                    el.child(color_picker(
                        &self.picker,
                        ColorPickerLabels {
                            label: "Fill color".into(),
                            apply: "Done".into(),
                            cancel: "Cancel".into(),
                        },
                        cx,
                    ))
                })
        }
    }

    fn setup<'a>(
        initial: Option<&str>,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<Host>,
        &'a mut VisualTestContext,
        Rc<RefCell<Vec<String>>>,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen_setup = seen.clone();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let picker = ColorPicker::new(initial, window, cx);
            let s1 = seen_setup.clone();
            cx.subscribe(&picker, move |_, _, ColorChanged(hex), _| {
                s1.borrow_mut().push(format!("changed:{hex}"));
            })
            .detach();
            let s2 = seen_setup.clone();
            cx.subscribe(&picker, move |_, _, ColorCommitted(hex), _| {
                s2.borrow_mut().push(format!("committed:{hex}"));
            })
            .detach();
            let s3 = seen_setup.clone();
            cx.subscribe(&picker, move |_, _, ColorCancelled, _| {
                s3.borrow_mut().push("cancelled".into());
            })
            .detach();
            Host {
                picker,
                other_focus: cx.focus_handle(),
                show: true,
            }
        });
        cx.update(|window, _| window.activate_window());
        (host, cx, seen)
    }

    fn redraw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    #[test]
    fn normalize_rrggbb_enforces_strict_six_hex_digits() {
        assert_eq!(normalize_rrggbb("#09A570").as_deref(), Some("#09a570"));
        assert_eq!(normalize_rrggbb("  #e4C790 ").as_deref(), Some("#e4c790"));
        assert_eq!(normalize_rrggbb("#12"), None);
        assert_eq!(normalize_rrggbb("#fff"), None);
        assert_eq!(normalize_rrggbb("09a570"), None);
        assert_eq!(normalize_rrggbb("#09a570ff"), None);
        assert_eq!(normalize_rrggbb("#zzzzzz"), None);
    }

    #[gpui::test]
    fn hex_input_commits_once_and_rejects_invalid_until_escape(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        cx.simulate_input("#09A570");
        redraw(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| host.read(cx).picker.read(cx).value.clone()),
            Some("#09a570".into())
        );
        assert!(
            seen.borrow()
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .eq(["committed:#09a570"])
        );

        // Invalid hex does not commit and Escape cancels cleanly.
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        cx.simulate_input("#12");
        redraw(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.read(|cx| host.read(cx).picker.read(cx).invalid));
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
        redraw(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["cancelled"]);
        // Blurring after Escape must not commit.
        cx.update(|window, cx| {
            let other = host.read(cx).other_focus.clone();
            window.focus(&other, cx);
        });
        redraw(cx);
        cx.run_until_parked();
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
    }

    #[gpui::test]
    fn hex_input_commits_valid_change_on_blur_and_rejects_invalid_on_blur(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        cx.simulate_input("#11aa22");
        redraw(cx);
        assert!(
            seen.borrow().iter().any(|e| e == "changed:#11aa22"),
            "expected live ColorChanged while typing valid hex: {:?}",
            *seen.borrow()
        );
        cx.update(|window, cx| {
            let other = host.read(cx).other_focus.clone();
            window.focus(&other, cx);
        });
        redraw(cx);
        cx.run_until_parked();
        assert!(
            seen.borrow()
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .eq(["committed:#11aa22"])
        );

        // Invalid hex on blur is rejected without committing.
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        cx.simulate_input("#bad");
        redraw(cx);
        cx.update(|window, cx| {
            let other = host.read(cx).other_focus.clone();
            window.focus(&other, cx);
        });
        redraw(cx);
        cx.run_until_parked();
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
        assert_eq!(
            cx.read(|cx| host.read(cx).picker.read(cx).value.clone()),
            Some("#11aa22".into())
        );
    }

    #[gpui::test]
    fn leaving_the_hex_field_for_a_slider_chooses_nothing_yet(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| picker.update(cx, |p, cx| p.focus_hex_input(window, cx)));
        redraw(cx);
        cx.simulate_input("#11aa22");
        redraw(cx);
        // A press on a bar moves the focus to its slider, as Tab does.
        cx.update(|window, cx| window.focus_next(cx));
        redraw(cx);
        cx.run_until_parked();
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
    }

    #[gpui::test]
    fn sliders_set_one_colour_together_before_it_is_chosen(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#ff0000"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        let (hue, lightness) = cx.read(|cx| {
            let picker = picker.read(cx);
            (picker.hue.clone(), picker.lightness.clone())
        });
        cx.update(|window, cx| {
            hue.update(cx, |s, cx| s.step_for_test(0.5, window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            lightness.update(cx, |s, cx| s.step_for_test(-0.3, window, cx));
        });
        cx.run_until_parked();
        let events = seen.borrow().clone();
        assert!(
            events.iter().all(|e| !e.starts_with("committed:")),
            "a released slider is no choice yet: {events:?}"
        );
        assert!(
            events.iter().filter(|e| e.starts_with("changed:")).count() >= 2,
            "expected a live change from each slider, got {events:?}"
        );
        let chosen = cx.update(|window, cx| picker.update(cx, |p, cx| p.commit_value(window, cx)));
        assert_eq!(chosen.as_deref(), Some("#006666"));
    }

    #[gpui::test]
    fn arrow_keys_on_a_focused_slider_move_the_slider(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#ff0000"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| picker.update(cx, |p, cx| p.focus_hex_input(window, cx)));
        redraw(cx);
        cx.update(|window, cx| window.focus_next(cx));
        redraw(cx);
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.read(|cx| {
            let picker = picker.read(cx);
            assert!(picker.hue.read(cx).value(cx) > 0.0, "the hue did not move");
            assert_eq!(picker.swatch_cursor, None, "the key went to the swatches");
        });
        let committed = |seen: &Rc<RefCell<Vec<String>>>| {
            let events = seen.borrow();
            let commits = events.iter().filter(|e| e.starts_with("committed:"));
            commits.cloned().collect::<Vec<_>>()
        };
        assert!(committed(&seen).is_empty());
        redraw(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let shown = cx.read(|cx| picker.read(cx).hex_field.read(cx).text().to_owned());
        assert_ne!(shown, "#ff0000");
        assert_eq!(committed(&seen), [format!("committed:{shown}")]);
    }

    #[gpui::test]
    fn a_swatch_the_pointer_only_passes_is_not_chosen(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        // The new window takes its size first, which forgets the pointer.
        cx.run_until_parked();
        redraw(cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        let swatch = cx
            .debug_bounds("color-picker-swatch-4-2")
            .expect("swatch 4-2 bounds")
            .center();
        cx.simulate_mouse_move(swatch, None, gpui::Modifiers::none());
        redraw(cx);
        cx.run_until_parked();
        let hovered = cx.read(|cx| picker.read(cx).preview().map(str::to_owned));
        assert_ne!(hovered.as_deref(), Some("#3b82f6"));
        assert_eq!(
            seen.borrow().last().cloned(),
            hovered.map(|hex| format!("changed:{hex}"))
        );

        let outside = gpui::point(px(0.), px(0.));
        cx.simulate_mouse_move(outside, None, gpui::Modifiers::none());
        redraw(cx);
        cx.run_until_parked();
        cx.read(|cx| {
            let picker = picker.read(cx);
            assert_eq!(picker.preview(), Some("#3b82f6"));
            assert_eq!(picker.hex_field.read(cx).text(), "#3b82f6");
        });
        let chosen = cx.update(|window, cx| picker.update(cx, |p, cx| p.commit_value(window, cx)));
        assert_eq!(chosen, None);
    }

    #[gpui::test]
    fn keyboard_arrows_and_enter_select_from_palette_grid(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        cx.update(|window, cx| {
            let focus = host.read(cx).picker.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        redraw(cx);
        cx.simulate_keystrokes("right");
        redraw(cx);
        cx.simulate_keystrokes("down");
        redraw(cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let events = seen.borrow().clone();
        let commits: Vec<_> = events
            .iter()
            .filter(|e| e.starts_with("committed:"))
            .collect();
        assert_eq!(
            commits.len(),
            1,
            "expected 1 commit from keyboard palette: {events:?}"
        );
        assert!(
            events.iter().filter(|e| e.starts_with("changed:")).count() >= 2,
            "expected live previews on arrow moves: {events:?}"
        );
    }

    #[gpui::test]
    fn invalid_hex_does_not_move_its_neighbours(cx: &mut TestAppContext) {
        let (host, cx, _) = setup(Some("#3b82f6"), cx);
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        let valid = cx.debug_bounds("color-picker-cancel").unwrap();
        cx.simulate_input("#zz");
        redraw(cx);
        cx.simulate_keystrokes("enter");
        redraw(cx);
        assert!(cx.read(|cx| host.read(cx).picker.read(cx).invalid));
        let invalid = cx.debug_bounds("color-picker-cancel").unwrap();
        assert!(
            (valid.left() - invalid.left()).abs() <= px(0.5),
            "{valid:?} {invalid:?}"
        );
        assert!(
            (valid.top() - invalid.top()).abs() <= px(0.5),
            "{valid:?} {invalid:?}"
        );
    }

    #[gpui::test]
    fn swatch_hover_ignores_stationary_pointer_on_mount_and_never_overwrites_edited_hex(
        cx: &mut TestAppContext,
    ) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        redraw(cx);
        let swatch_a = cx
            .debug_bounds("color-picker-swatch-0-0")
            .expect("swatch 0-0 bounds")
            .center();
        let swatch_b = cx
            .debug_bounds("color-picker-swatch-4-2")
            .expect("swatch 4-2 bounds")
            .center();

        // Unmount the picker, place the pointer over swatch_a, then mount a fresh
        // picker right underneath it (matching clicking a custom colour button that
        // opens the picker in place).
        cx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.show = false;
                cx.notify();
            });
        });
        redraw(cx);
        cx.simulate_mouse_move(swatch_a, None, gpui::Modifiers::none());
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            let fresh = ColorPicker::new(Some("#3b82f6"), window, cx);
            let s1 = seen.clone();
            cx.subscribe(&fresh, move |_, ColorChanged(hex), _| {
                s1.borrow_mut().push(format!("changed:{hex}"));
            })
            .detach();
            let s2 = seen.clone();
            cx.subscribe(&fresh, move |_, ColorCommitted(hex), _| {
                s2.borrow_mut().push(format!("committed:{hex}"));
            })
            .detach();
            fresh.update(cx, |p, cx| p.focus_hex_input(window, cx));
            host.update(cx, |h, cx| {
                h.picker = fresh;
                h.show = true;
                cx.notify();
            });
        });
        redraw(cx);
        cx.run_until_parked();
        assert!(
            seen.borrow().is_empty(),
            "stationary pointer under newly mounted picker must not preview swatch: {:?}",
            *seen.borrow()
        );
        assert_eq!(
            cx.read(|cx| host
                .read(cx)
                .picker
                .read(cx)
                .hex_field
                .read(cx)
                .text()
                .to_owned()),
            "#3b82f6"
        );

        // User starts typing in the hex field; moving pointer across swatches must NOT overwrite it.
        cx.simulate_input("#12");
        redraw(cx);
        cx.simulate_mouse_move(swatch_b, None, gpui::Modifiers::none());
        redraw(cx);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| host
                .read(cx)
                .picker
                .read(cx)
                .hex_field
                .read(cx)
                .text()
                .to_owned()),
            "#12",
            "hovering a swatch while editing hex must not overwrite hex input"
        );

        // Once focus leaves the hex field (and invalid text did not commit), moving over a swatch previews.
        cx.update(|window, cx| {
            let other = host.read(cx).other_focus.clone();
            window.focus(&other, cx);
        });
        redraw(cx);
        seen.borrow_mut().clear();
        cx.simulate_mouse_move(swatch_a, None, gpui::Modifiers::none());
        redraw(cx);
        cx.run_until_parked();
        assert!(
            seen.borrow().iter().any(|e| e.starts_with("changed:")),
            "expected swatch hover preview after real pointer move when not editing hex: {:?}",
            *seen.borrow()
        );
    }

    #[gpui::test]
    fn saturation_and_lightness_readouts_follow_the_active_locale(cx: &mut TestAppContext) {
        use crate::shell::catalog::{Strings, language};

        let mid = hsla(0.5, 0.5, 0.5, 1.0);
        let full = hsla(0.0, 1.0, 1.0, 1.0);

        for (code, expected_mid, expected_full) in [
            ("de", "50\u{a0}%", "100\u{a0}%"),
            ("es", "50\u{a0}%", "100\u{a0}%"),
            ("fr", "50\u{a0}%", "100\u{a0}%"),
            ("ru", "50\u{a0}%", "100\u{a0}%"),
            ("en", "50%", "100%"),
            ("it", "50%", "100%"),
            ("nl", "50%", "100%"),
            ("pt", "50%", "100%"),
            ("pt-BR", "50%", "100%"),
        ] {
            cx.update(|cx| {
                let mut settings = Settings::load(None);
                settings.active.strings = Strings::new(language(code));
                cx.set_global(settings);
                let (h, s, l) = hsl_readouts(mid, cx);
                assert_eq!(h, "180°", "locale {code}");
                assert_eq!(s, expected_mid, "locale {code} saturation");
                assert_eq!(l, expected_mid, "locale {code} lightness");
                let (_, s_full, l_full) = hsl_readouts(full, cx);
                assert_eq!(s_full, expected_full, "locale {code} full saturation");
                assert_eq!(l_full, expected_full, "locale {code} full lightness");
            });
        }

        // Render the picker under German settings and assert the rendered readout elements.
        cx.update(|cx| {
            let mut settings = Settings::load(None);
            settings.active.strings = Strings::new(language("de"));
            cx.set_global(settings);
            crate::field::install(cx);
            crate::ui::install(cx);
        });
        let (_host, cx) = cx.add_window_view(|window, cx| Host {
            picker: ColorPicker::new(Some("#40bfbf"), window, cx),
            other_focus: cx.focus_handle(),
            show: true,
        });
        redraw(cx);
        assert!(cx.debug_bounds("color-picker-readout-H:180°").is_some());
        assert!(
            cx.debug_bounds("color-picker-readout-S:50\u{a0}%")
                .is_some()
        );
        assert!(
            cx.debug_bounds("color-picker-readout-L:50\u{a0}%")
                .is_some()
        );
        assert!(cx.debug_bounds("color-picker-readout-S:50%").is_none());
        assert!(cx.debug_bounds("color-picker-readout-L:50%").is_none());
    }
}
