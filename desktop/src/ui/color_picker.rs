//! A colour picker for arbitrary `#rrggbb` annotation colours built on Next's
//! own [`Field`] (`desktop/src/field.rs`), [`crate::ui::Slider`] HSL controls
//! behind [`crate::ui::Disclosure`], a "Used lately" row, and a fixed palette
//! swatch grid (D35: one owner per text-field mechanism, avoiding
//! `gpui_component::input` and its Windows `NativeMenu` / GDI+ dependency).
//!
//! Feature code keeps an `Entity<ColorPicker>`, renders it with [`color_picker`]
//! using localized [`ColorPickerLabels`], and subscribes to [`ColorChanged`] for
//! live preview updates, [`ColorCommitted`] for the single undoable commit, and
//! [`ColorCancelled`] for Escape / Cancel dismissal.

use super::swatch;
use crate::field::{CancelSearch, CommitSearch, Field};
use crate::shell::{
    settings::{Settings, normalize_recent_annotation_colors},
    theme::{KeyboardControl as _, Theme},
};
use crate::ui::ControlStates as _;
use crate::ui::disclosure::Disclosure;
use crate::ui::slider::{Slider, SliderChanged, SliderRange, slider_over_track};
use crate::ui::tokens::{
    ANNOTATION_COLOR_CONTROL_SIZE, CONTROL_RADIUS, RADIUS_SM, SPACE_2XL, SPACE_3XL, SPACE_3XS,
    SPACE_9XL, SPACE_SM, SPACE_XL, TEXT_SIZE_BODY, TEXT_SIZE_CAPTION,
};
use crate::ui::tooltip::TooltipExt as _;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, hsla,
    linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};

/// Live `#rrggbb` preview update while typing a valid hex colour, hovering a
/// palette swatch, or dragging an HSL slider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorChanged(pub String);

/// Single undoable commit of a lowercase `#rrggbb` colour (swatch activation,
/// valid hex Enter/Done/blur, or Enter from a fine-tuning slider).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorCommitted(pub String);

/// Dismissal without committing (Escape or Cancel button).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorCancelled;

/// Localized colour and shade words supplied by the caller so `ui/` holds no
/// language literals.
#[derive(Clone, Debug)]
pub struct ColorNameWords {
    pub black: SharedString,
    pub white: SharedString,
    pub gray: SharedString,
    pub medium_gray: SharedString,
    pub red: SharedString,
    pub orange: SharedString,
    pub yellow: SharedString,
    pub green: SharedString,
    pub cyan: SharedString,
    pub blue: SharedString,
    pub purple: SharedString,
    pub pink: SharedString,
    pub shade_gray: SharedString,
    pub shade_red: SharedString,
    pub shade_orange: SharedString,
    pub shade_yellow: SharedString,
    pub shade_green: SharedString,
    pub shade_cyan: SharedString,
    pub shade_blue: SharedString,
    pub shade_purple: SharedString,
    pub shade_pink: SharedString,
    pub very_dark: SharedString,
    pub dark: SharedString,
    pub bright: SharedString,
    pub light: SharedString,
    pub pale: SharedString,
}

impl ColorNameWords {
    /// Returns a human-readable localized colour name for any `Hsla` colour.
    pub fn name(&self, color: Hsla) -> SharedString {
        let Hsla { h, s, l, .. } = color;
        if s < 0.10 || l < 0.07 || l > 0.95 {
            if l < 0.08 {
                return self.black.clone();
            }
            if l > 0.94 {
                return self.white.clone();
            }
            return match l {
                l if l < 0.25 => self.very_dark.replace("{color}", &self.shade_gray).into(),
                l if l < 0.39 => self.dark.replace("{color}", &self.shade_gray).into(),
                l if l < 0.52 => self.gray.clone(),
                l if l < 0.65 => self.medium_gray.clone(),
                l if l < 0.80 => self.light.replace("{color}", &self.shade_gray).into(),
                _ => self.pale.replace("{color}", &self.shade_gray).into(),
            };
        }
        let deg = (h * 360.0).rem_euclid(360.0);
        let (base, shade_word) = if !(15.0..345.0).contains(&deg) {
            (&self.red, &self.shade_red)
        } else if deg < 40.0 {
            (&self.orange, &self.shade_orange)
        } else if deg < 75.0 {
            (&self.yellow, &self.shade_yellow)
        } else if deg < 165.0 {
            (&self.green, &self.shade_green)
        } else if deg < 202.0 {
            (&self.cyan, &self.shade_cyan)
        } else if deg < 245.0 {
            (&self.blue, &self.shade_blue)
        } else if deg < 295.0 {
            (&self.purple, &self.shade_purple)
        } else {
            (&self.pink, &self.shade_pink)
        };
        match l {
            l if l < 0.25 => self.very_dark.replace("{color}", shade_word).into(),
            l if l < 0.39 => self.dark.replace("{color}", shade_word).into(),
            l if l < 0.52 => base.clone(),
            l if l < 0.65 => self.bright.replace("{color}", shade_word).into(),
            l if l < 0.80 => self.light.replace("{color}", shade_word).into(),
            _ => self.pale.replace("{color}", shade_word).into(),
        }
    }

    /// Returns a human-readable localized colour name for a `#rrggbb` string.
    pub fn name_hex(&self, hex: &str) -> SharedString {
        parse_rrggbb(hex)
            .map(|color| self.name(color))
            .unwrap_or_else(|| hex.to_owned().into())
    }
}

/// Localized labels supplied by the caller (no library `rust-i18n` strings).
#[derive(Clone, Debug)]
pub struct ColorPickerLabels {
    pub title: SharedString,
    pub subtitle: SharedString,
    pub used_lately: SharedString,
    pub fine_tuning: SharedString,
    pub hue: SharedString,
    pub saturation: SharedString,
    pub lightness: SharedString,
    pub apply: SharedString,
    pub cancel: SharedString,
    pub colors: ColorNameWords,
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

/// Curated 9-column × 6-shade fixed HSL palette (neutral gray scale + 8 spectral hues
/// across 6 lightness stops; every swatch emits a `#rrggbb` value and never moves).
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
    grid_focus: FocusHandle,
    sliders_focus: FocusHandle,
    hex_field: Entity<Field>,
    hue: Entity<Slider>,
    saturation: Entity<Slider>,
    lightness: Entity<Slider>,
    recent: Vec<String>,
    fine_tuning_open: bool,
    value: Option<String>,
    preview: Option<String>,
    invalid: bool,
    cancelled: bool,
    syncing_field: bool,
    initial_pointer: Point<Pixels>,
    pointer_moved: bool,
    /// The swatch under the pointer. Only the preview square shows it: it is no choice.
    hovered: Option<String>,
    /// Currently highlighted `(col, row)` for keyboard navigation (`row == depth` is Used lately).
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
    pub fn new(
        initial: Option<&str>,
        recent: Vec<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let initial_hex = initial.and_then(normalize_rrggbb);
        let recent = normalize_recent_annotation_colors(recent);
        let initial_hsla = initial_hex
            .as_deref()
            .and_then(parse_rrggbb)
            .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 1.0));
        cx.new(|cx| {
            // `focus` spans the whole picker for `contains_focused`; `grid_focus` is the
            // swatch-grid tab stop in visual order after Cancel/Done and before Fine tuning.
            let focus = cx.focus_handle();
            let grid_focus = cx.focus_handle().tab_stop(true);
            let sliders_focus = cx.focus_handle();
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
                            cx.notify();
                        }
                    } else if this.invalid {
                        this.invalid = false;
                        cx.notify();
                    }
                }),
                cx.on_blur(&hex_focus, window, |this: &mut Self, window, cx| {
                    // Clicking Fine tuning, a slider, or a swatch keeps focus inside the picker.
                    if !this.focus.contains_focused(window, cx) {
                        this.commit_if_editing(window, cx);
                    }
                }),
                cx.on_blur(&grid_focus, window, |this: &mut Self, _, cx| {
                    if this.cursor_by_key {
                        this.cursor_by_key = false;
                        if this.hovered.take().is_some()
                            && let Some(hex) = this.chosen()
                        {
                            cx.emit(ColorChanged(hex.to_owned()));
                        }
                        cx.notify();
                    }
                }),
            ];

            // Letting go of a slider chooses nothing yet: the other two may still follow.
            // Done, Enter or closing the picker takes what the hex field holds.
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
                grid_focus,
                sliders_focus,
                hex_field,
                hue,
                saturation,
                lightness,
                recent,
                fine_tuning_open: false,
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

    /// Commits a valid edited `#rrggbb` value when focus leaves the picker.
    fn commit_if_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hex) = self.commit_value(window, cx) {
            cx.emit(ColorCommitted(hex));
        }
    }

    /// The valid `#rrggbb` typed into the hex field when it differs from the
    /// committed value.
    pub fn typed(&self, cx: &App) -> Option<String> {
        if self.cancelled || self.hex_field.read(cx).is_composing() {
            return None;
        }
        let hex = normalize_rrggbb(self.hex_field.read(cx).text())?;
        (self.value.as_deref() != Some(hex.as_str())).then_some(hex)
    }

    /// Commits a valid edited `#rrggbb` value without emitting [`ColorCommitted`] and
    /// returns it when it is new. Like [`super::NumberField::commit_value`], for a caller that
    /// closes the picker or starts an action right after it.
    pub fn commit_value(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let hex = self.typed(cx)?;
        let color = parse_rrggbb(&hex)?;
        self.settle_color(color, &hex, window, cx);
        Some(hex)
    }

    /// Focuses the `#rrggbb` text field and selects its contents so typing
    /// replaces it immediately.
    pub fn focus_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancelled = false;
        let focus = self.hex_field.focus_handle(cx);
        window.focus(&focus, cx);
        self.hex_field.update(cx, |field, cx| {
            field.select_everything(window, cx);
        });
    }

    /// Validates and commits whatever is currently in the hex input.
    /// Rejects invalid values inline without closing or mutating `value`.
    pub fn commit_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.hex_field.read(cx).is_composing() {
            return false;
        }
        let raw = self.hex_field.read(cx).text().to_owned();
        if let Some(hex) = normalize_rrggbb(&raw)
            && let Some(color) = parse_rrggbb(&hex)
        {
            self.commit_color(color, hex, window, cx);
            true
        } else {
            self.invalid = true;
            cx.notify();
            false
        }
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

    fn sync_sliders(&mut self, color: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        self.hue
            .update(cx, |s, cx| s.set_value(color.h, window, cx));
        self.saturation
            .update(cx, |s, cx| s.set_value(color.s, window, cx));
        self.lightness
            .update(cx, |s, cx| s.set_value(color.l, window, cx));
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

    /// Updates live preview from pointer hover over a swatch only after the
    /// pointer has genuinely moved since the picker mounted.
    fn hover_swatch(&mut self, color: Hsla, window: &Window, cx: &mut Context<Self>) {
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

    /// Previews an arrow-browsed swatch without modifying the hex field so
    /// clicking outside never commits a merely-browsed swatch.
    fn browse_swatch(&mut self, color: Hsla, cx: &mut Context<Self>) {
        let hex = format_rrggbb(color);
        if self.hovered.as_deref() == Some(hex.as_str()) {
            return;
        }
        self.hovered = Some(hex.clone());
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

    fn swatch_at(&self, col: usize, row: usize) -> Option<(Hsla, String)> {
        let rows = palette_rows();
        let depth = rows.first().map_or(0, Vec::len);
        if row < depth {
            let color = rows.get(col).and_then(|r| r.get(row)).copied()?;
            Some((color, format_rrggbb(color)))
        } else if row == depth {
            let hex = self.recent.get(col)?;
            let color = parse_rrggbb(hex)?;
            Some((color, hex.clone()))
        } else {
            None
        }
    }

    fn step_swatch(&mut self, dx: isize, dy: isize, cx: &mut Context<Self>) {
        let rows = palette_rows();
        if rows.is_empty() || rows[0].is_empty() {
            return;
        }
        let cols = rows.len() as isize;
        let depth = rows[0].len();
        let total_rows = (depth + usize::from(!self.recent.is_empty())) as isize;
        let (col, row) = self.swatch_cursor.unwrap_or((0, 0));
        let next_row = (row as isize + dy).rem_euclid(total_rows) as usize;
        let row_cols = if next_row == depth {
            self.recent.len() as isize
        } else {
            cols
        };
        let next_col = if dy != 0 {
            col.min((row_cols - 1).max(0) as usize)
        } else {
            (col as isize + dx).rem_euclid(row_cols) as usize
        };
        self.swatch_cursor = Some((next_col, next_row));
        self.cursor_by_key = true;
        if let Some((color, _)) = self.swatch_at(next_col, next_row) {
            self.browse_swatch(color, cx);
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let on_grid = self.grid_focus.is_focused(window);
        let on_slider = self.sliders_focus.contains_focused(window, cx);
        match event.keystroke.key.as_str() {
            "escape" if !m.shift => {
                cx.stop_propagation();
                self.cancel(cx);
            }
            "left" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(-1, 0, cx);
            }
            "right" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(1, 0, cx);
            }
            "up" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(0, -1, cx);
            }
            "down" if on_grid => {
                cx.stop_propagation();
                self.step_swatch(0, 1, cx);
            }
            // A slider has no use for Enter: there it takes the colour, as in the hex field.
            // Other controls (Fine tuning disclosure, Cancel, Done) keep their own Enter action.
            "enter" if on_slider => {
                cx.stop_propagation();
                self.commit_hex_input(window, cx);
            }
            "enter" | "space" if on_grid => {
                let (col, row) = self.swatch_cursor.unwrap_or((0, 0));
                if let Some((color, hex)) = self.swatch_at(col, row) {
                    cx.stop_propagation();
                    self.commit_color(color, hex, window, cx);
                }
            }
            _ => {}
        }
    }
}

fn slider_track(stops: Vec<Hsla>, border: Hsla, scale: f32) -> impl IntoElement {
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
        .h(px(SPACE_2XL * scale))
        .flex()
        .overflow_hidden()
        .rounded_full()
        .border_1()
        .border_color(border)
        .children(segments)
}

fn hsl_slider_row(
    name: SharedString,
    slider: &Entity<Slider>,
    stops: Vec<Hsla>,
    readout: String,
    scale: f32,
    theme: Theme,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(SPACE_3XS * scale))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(SPACE_SM * scale))
                .child(
                    div()
                        .text_size(px(TEXT_SIZE_CAPTION * scale))
                        .text_color(theme.muted)
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SIZE_CAPTION * scale))
                        .text_color(theme.text)
                        .child(readout),
                ),
        )
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ANNOTATION_COLOR_CONTROL_SIZE * scale))
                .child(slider_track(stops, theme.border, scale))
                .child(slider_over_track(slider, name, theme.text, cx)),
        )
}

/// Renders the `#rrggbb` colour picker panel with title and scope line, live
/// preview, hex field, fixed 24×24 named palette grid, optional "Used lately"
/// row, and "Fine tuning" disclosure with Hue, Saturation and Lightness sliders.
pub fn color_picker(
    picker: &Entity<ColorPicker>,
    labels: ColorPickerLabels,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let (dark, scale) = cx
        .try_global::<Settings>()
        .map_or((false, 1.0), |settings| {
            (settings.active.dark, settings.active.scale())
        });
    let theme = Theme::new(dark);

    let read = picker.read(cx);
    let focus = read.focus.clone();
    let grid_focus = read.grid_focus.clone();
    let sliders_focus = read.sliders_focus.clone();
    let invalid = read.invalid;
    let fine_tuning_open = read.fine_tuning_open;
    let recent = read.recent.clone();
    let preview_hex = read.chosen().map(str::to_owned);
    let preview_hsla = preview_hex
        .as_deref()
        .and_then(parse_rrggbb)
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 1.0));
    let square = read.preview().and_then(parse_rrggbb);
    let swatch_cursor = read.swatch_cursor;
    let grid_focused = grid_focus.is_focused(window);
    let key_cursor = if grid_focused && (read.cursor_by_key || window.last_input_was_keyboard()) {
        Some(swatch_cursor.unwrap_or((0, 0)))
    } else {
        None
    };
    let hex_field = read.hex_field.clone();
    let hue = read.hue.clone();
    let saturation = read.saturation.clone();
    let lightness = read.lightness.clone();

    let rows = palette_rows();
    let depth = rows.first().map_or(0, Vec::len);
    let swatch_size = px(ANNOTATION_COLOR_CONTROL_SIZE * scale);
    let swatch_gap = px(SPACE_SM * scale);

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
    let picker_fine_tuning = picker.clone();

    let mut grid = div()
        .debug_selector(|| "color-picker-palette".into())
        .flex()
        .flex_col()
        .gap(swatch_gap);
    for row_ix in 0..depth {
        let mut line = div().flex().items_center().gap(swatch_gap);
        for (col_ix, scale_col) in rows.iter().enumerate() {
            let color = scale_col[row_ix];
            let hex = format_rrggbb(color);
            let chosen = preview_hex.as_deref() == Some(hex.as_str());
            let highlighted = key_cursor == Some((col_ix, row_ix));
            let color_name = labels.colors.name_hex(&hex);
            let picker_click = picker.clone();
            let hex_click = hex.clone();
            let picker_hover = picker.clone();
            let id = SharedString::from(format!("color-picker-swatch-{col_ix}-{row_ix}"));
            line = line.child(
                swatch::swatch(id, Some(color), chosen, swatch_size, theme)
                    .debug_selector(move || format!("color-picker-swatch-{col_ix}-{row_ix}"))
                    .role(Role::RadioButton)
                    .aria_label(color_name.clone())
                    .aria_selected(chosen)
                    .app_tooltip(color_name, "")
                    .when(highlighted, |swatch| {
                        swatch
                            .aria_active_descendant()
                            .shadow(swatch::focus_ring(theme))
                    })
                    .rounded(px(RADIUS_SM * scale))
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

    let used_lately_section = (!recent.is_empty()).then(|| {
        let mut recent_row = div().flex().items_center().gap(swatch_gap);
        for (col_ix, hex) in recent.iter().enumerate() {
            let Some(color) = parse_rrggbb(hex) else {
                continue;
            };
            let chosen = preview_hex.as_deref() == Some(hex.as_str());
            let highlighted = key_cursor == Some((col_ix, depth));
            let base_name = labels.colors.name_hex(hex);
            let color_label: SharedString = format!("{base_name} ({hex})").into();
            let picker_click = picker.clone();
            let hex_click = hex.clone();
            let picker_hover = picker.clone();
            let id = SharedString::from(format!("color-picker-recent-{col_ix}"));
            recent_row = recent_row.child(
                swatch::swatch(id, Some(color), chosen, swatch_size, theme)
                    .debug_selector(move || format!("color-picker-recent-{col_ix}"))
                    .role(Role::RadioButton)
                    .aria_label(color_label.clone())
                    .aria_selected(chosen)
                    .app_tooltip(color_label, "")
                    .when(highlighted, |swatch| {
                        swatch
                            .aria_active_descendant()
                            .shadow(swatch::focus_ring(theme))
                    })
                    .rounded(px(RADIUS_SM * scale))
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
                            p.swatch_cursor = Some((col_ix, depth));
                            p.cursor_by_key = false;
                            p.commit_color(color, hex_click.clone(), window, cx);
                        });
                    }),
            );
        }
        div()
            .debug_selector(|| "color-picker-used-lately".into())
            .flex()
            .flex_col()
            .gap(px(SPACE_SM * scale))
            .child(
                div()
                    .text_size(px(TEXT_SIZE_CAPTION * scale))
                    .text_color(theme.muted)
                    .child(labels.used_lately.clone()),
            )
            .child(recent_row)
    });

    let fine_tuning = Disclosure::new(
        "color-picker-fine-tuning",
        labels.fine_tuning.clone(),
        fine_tuning_open,
        move |open, _, cx| {
            picker_fine_tuning.update(cx, |p, cx| {
                p.fine_tuning_open = open;
                cx.notify();
            });
        },
    )
    .child(
        div()
            .debug_selector(|| "color-picker-fine-tuning-body".into())
            .track_focus(&sliders_focus)
            .flex()
            .flex_col()
            .gap(px(SPACE_SM * scale))
            .pt(px(SPACE_SM * scale))
            .child(hsl_slider_row(
                labels.hue.clone(),
                &hue,
                hue_stops,
                format!("{:.0}°", preview_hsla.h * 360.0),
                scale,
                theme,
                cx,
            ))
            .child(hsl_slider_row(
                labels.saturation.clone(),
                &saturation,
                sat_stops,
                format!("{:.0}%", preview_hsla.s * 100.0),
                scale,
                theme,
                cx,
            ))
            .child(hsl_slider_row(
                labels.lightness.clone(),
                &lightness,
                lit_stops,
                format!("{:.0}%", preview_hsla.l * 100.0),
                scale,
                theme,
                cx,
            )),
    );

    let picker_move = picker.clone();
    div()
        .id("ui-color-picker")
        .role(Role::Group)
        .aria_label(labels.title.clone())
        .aria_description(labels.subtitle.clone())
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
        .gap(px(SPACE_3XL * scale))
        .p(px(SPACE_9XL * scale))
        .rounded(px(CONTROL_RADIUS * scale))
        .bg(theme.overlay)
        .text_color(theme.text)
        .text_sm()
        // Title + line below saying what the colour applies to
        .child(
            div()
                .id("color-picker-header")
                .flex()
                .flex_col()
                .gap(px(SPACE_3XS * scale))
                .child(
                    div()
                        .debug_selector(|| "color-picker-title".into())
                        .text_size(px(TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(labels.title.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "color-picker-subtitle".into())
                        .text_size(px(TEXT_SIZE_CAPTION * scale))
                        .text_color(theme.muted)
                        .child(labels.subtitle.clone()),
                ),
        )
        // Top control row: live preview square, #rrggbb field, Cancel, Done
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(SPACE_SM * scale))
                .child(
                    div()
                        .size(swatch_size)
                        .flex_none()
                        .rounded(px(RADIUS_SM * scale))
                        .border_1()
                        .border_color(if invalid { theme.error } else { theme.border })
                        .when_some(square, |s, color| s.bg(color)),
                )
                .child(
                    div()
                        .rounded(px(CONTROL_RADIUS * scale))
                        .border_1()
                        .border_color(if invalid {
                            theme.error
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
                        .keyboard_control(theme)
                        .rounded(px(CONTROL_RADIUS * scale))
                        .px(px(SPACE_XL * scale))
                        .py(px(SPACE_SM * scale))
                        .control_states(theme.raised, false)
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
                        .debug_selector(|| "color-picker-apply".into())
                        .role(Role::Button)
                        .aria_label(labels.apply.clone())
                        .keyboard_control(theme)
                        .rounded(px(CONTROL_RADIUS * scale))
                        .px(px(SPACE_XL * scale))
                        .py(px(SPACE_SM * scale))
                        .border_1()
                        .border_color(theme.border)
                        .control_states(theme.raised, false)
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
        // Fixed palette swatch grid (24×24 squares; never moves) + optional "Used lately" row
        .child(
            div()
                .id("color-picker-swatches")
                .debug_selector(|| "color-picker-swatches".into())
                .track_focus(&grid_focus)
                .flex()
                .flex_col()
                .gap(px(SPACE_3XL * scale))
                .child(grid)
                .children(used_lately_section),
        )
        // Collapsible "Fine tuning" section with Hue, Saturation, Lightness sliders
        .child(fine_tuning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{TestAppContext, VisualTestContext};
    use std::{cell::RefCell, collections::HashSet, rc::Rc};

    fn test_words() -> ColorNameWords {
        ColorNameWords {
            black: "Black".into(),
            white: "White".into(),
            gray: "Gray".into(),
            medium_gray: "Medium gray".into(),
            red: "Red".into(),
            orange: "Orange".into(),
            yellow: "Yellow".into(),
            green: "Green".into(),
            cyan: "Cyan".into(),
            blue: "Blue".into(),
            purple: "Purple".into(),
            pink: "Pink".into(),
            shade_gray: "gray".into(),
            shade_red: "red".into(),
            shade_orange: "orange".into(),
            shade_yellow: "yellow".into(),
            shade_green: "green".into(),
            shade_cyan: "cyan".into(),
            shade_blue: "blue".into(),
            shade_purple: "purple".into(),
            shade_pink: "pink".into(),
            very_dark: "Very dark {color}".into(),
            dark: "Dark {color}".into(),
            bright: "Bright {color}".into(),
            light: "Light {color}".into(),
            pale: "Pale {color}".into(),
        }
    }

    fn test_labels() -> ColorPickerLabels {
        ColorPickerLabels {
            title: "Note color".into(),
            subtitle: "Applies to this note".into(),
            used_lately: "Used lately".into(),
            fine_tuning: "Fine tuning".into(),
            hue: "Hue".into(),
            saturation: "Saturation".into(),
            lightness: "Lightness".into(),
            apply: "Done".into(),
            cancel: "Cancel".into(),
            colors: test_words(),
        }
    }

    struct Host {
        picker: Entity<ColorPicker>,
        other_focus: FocusHandle,
        show: bool,
    }

    impl gpui::Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    div()
                        .id("other-focus-target")
                        .track_focus(&self.other_focus),
                )
                .when(self.show, |el| {
                    el.child(color_picker(&self.picker, test_labels(), window, cx))
                })
        }
    }

    fn setup_with_recent<'a>(
        initial: Option<&str>,
        recent: Vec<String>,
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
            let picker = ColorPicker::new(initial, recent, window, cx);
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

    fn setup<'a>(
        initial: Option<&str>,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<Host>,
        &'a mut VisualTestContext,
        Rc<RefCell<Vec<String>>>,
    ) {
        setup_with_recent(initial, Vec::new(), cx)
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

    #[test]
    fn every_fixed_palette_colour_and_custom_colour_has_a_distinct_plain_name() {
        let words = test_words();
        let rows = palette_rows();
        let mut names = HashSet::new();
        for col in &rows {
            for &color in col {
                let hex = format_rrggbb(color);
                let name = words.name_hex(&hex);
                assert!(!name.is_empty(), "empty colour name for {hex}");
                assert!(
                    !name.contains('#'),
                    "fixed swatch name should be a plain colour name, got {name}"
                );
                assert!(
                    names.insert(name.clone()),
                    "duplicate colour name {name:?} for {hex}"
                );
            }
        }
        assert_eq!(names.len(), 54);
        assert_eq!(words.name_hex("#000000"), "Black");
        assert_eq!(words.name_hex("#ffffff"), "White");
        assert_eq!(words.name_hex("#ffd400"), "Yellow");
        assert_eq!(words.name_hex("#09a570"), "Dark green");
    }

    #[gpui::test]
    fn squares_are_24px_used_lately_hides_when_empty_and_fine_tuning_starts_closed(
        cx: &mut TestAppContext,
    ) {
        let (_host, cx, _) = setup(Some("#3b82f6"), cx);
        redraw(cx);
        let swatch = cx
            .debug_bounds("color-picker-swatch-0-0")
            .expect("swatch 0-0 bounds");
        assert_eq!(swatch.size.width, px(24.0));
        assert_eq!(swatch.size.height, px(24.0));
        assert!(cx.debug_bounds("color-picker-title").is_some());
        assert!(cx.debug_bounds("color-picker-subtitle").is_some());
        assert!(
            cx.debug_bounds("color-picker-used-lately").is_none(),
            "Used lately must stay hidden when empty"
        );
        assert!(
            cx.debug_bounds("color-picker-fine-tuning-body").is_none(),
            "Fine tuning sliders must start collapsed"
        );

        // Clicking Fine tuning reveals the Hue, Saturation and Lightness sliders.
        let trigger = cx
            .debug_bounds("color-picker-fine-tuning-trigger")
            .expect("fine tuning trigger bounds")
            .center();
        cx.simulate_click(trigger, gpui::Modifiers::none());
        redraw(cx);
        assert!(
            cx.debug_bounds("color-picker-fine-tuning-body").is_some(),
            "clicking Fine tuning must reveal the sliders"
        );
    }

    #[gpui::test]
    fn every_color_picker_control_and_swatch_is_named_for_screen_readers(cx: &mut TestAppContext) {
        let (_host, cx, _) = setup_with_recent(
            Some("#09a570"),
            vec!["#09a570".into(), "#aa22cc".into()],
            cx,
        );
        cx.simulate_accessibility_activation();
        redraw(cx);
        let trigger = cx
            .debug_bounds("color-picker-fine-tuning-trigger")
            .expect("fine tuning trigger")
            .center();
        cx.simulate_click(trigger, gpui::Modifiers::none());
        redraw(cx);

        let (unnamed, labels, radio_labels) = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let unnamed = crate::ui::a11y_unnamed("color-picker", window);
            let nodes = crate::ui::a11y_nodes(window);
            let mut labels = Vec::new();
            let mut radio_labels = Vec::new();
            for node in nodes.values() {
                let aria = &node["aria"];
                let role = aria["role"].as_str().unwrap_or_default();
                let label = aria["label"].as_str().unwrap_or_default().to_owned();
                if !label.is_empty() {
                    labels.push((role.to_owned(), label.clone()));
                }
                if role == "RadioButton" {
                    radio_labels.push(label);
                }
            }
            (unnamed, labels, radio_labels)
        });
        assert!(
            unnamed.is_empty(),
            "unnamed controls in picker: {unnamed:#?}"
        );
        // 54 fixed swatches + 2 Used lately swatches all have colour names.
        assert_eq!(radio_labels.len(), 56);
        assert!(radio_labels.iter().all(|l| !l.trim().is_empty()));
        assert!(
            radio_labels.iter().any(|l| l == "Dark green (#09a570)"),
            "expected named recent swatch in {radio_labels:?}"
        );
        for expected in [
            ("Button", "Fine tuning"),
            ("Slider", "Hue"),
            ("Slider", "Saturation"),
            ("Slider", "Lightness"),
        ] {
            assert!(
                labels
                    .iter()
                    .any(|(r, l)| r == expected.0 && l == expected.1),
                "missing accessible {expected:?} in {labels:?}"
            );
        }
    }

    #[gpui::test]
    fn used_lately_shows_remembered_colours_without_moving_fixed_swatches(cx: &mut TestAppContext) {
        let first_fixed = format_rrggbb(palette_rows()[0][0]);
        let (host, cx, seen) = setup_with_recent(
            Some("#09a570"),
            vec!["#09a570".into(), "#aa22cc".into()],
            cx,
        );
        redraw(cx);
        assert!(cx.debug_bounds("color-picker-used-lately").is_some());
        // The chosen recent swatch displays a visible check mark.
        assert!(
            cx.debug_bounds("swatch-check-09a570").is_some(),
            "chosen colour must show a visible check mark"
        );
        // The fixed palette keeps its original first cell untouched.
        let fixed_top_left = cx
            .debug_bounds("color-picker-swatch-0-0")
            .expect("fixed 0-0")
            .center();
        cx.simulate_click(fixed_top_left, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            seen.borrow()
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![format!("committed:{first_fixed}")]
        );

        // Clicking a "Used lately" swatch commits that remembered colour.
        seen.borrow_mut().clear();
        let second_recent = cx
            .debug_bounds("color-picker-recent-1")
            .expect("recent 1 bounds")
            .center();
        cx.simulate_click(second_recent, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            seen.borrow()
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .cloned()
                .collect::<Vec<_>>(),
            vec!["committed:#aa22cc"]
        );
        let picker = host.read_with(cx, |h, _| h.picker.clone());
        assert_eq!(
            cx.read(|cx| picker.read(cx).value.as_deref().map(str::to_owned)),
            Some("#aa22cc".into())
        );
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
    fn opening_fine_tuning_from_hex_field_keeps_picker_open(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| picker.update(cx, |p, cx| p.focus_hex_input(window, cx)));
        redraw(cx);
        cx.simulate_input("#11aa22");
        redraw(cx);
        let trigger = cx
            .debug_bounds("color-picker-fine-tuning-trigger")
            .expect("fine tuning trigger")
            .center();
        cx.simulate_click(trigger, gpui::Modifiers::none());
        redraw(cx);
        cx.run_until_parked();
        assert!(
            seen.borrow().iter().all(|e| !e.starts_with("committed:")),
            "opening Fine tuning must not commit early: {:?}",
            *seen.borrow()
        );
        assert!(cx.debug_bounds("color-picker-fine-tuning-body").is_some());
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
        redraw(cx);
        let trigger = cx
            .debug_bounds("color-picker-fine-tuning-trigger")
            .expect("fine tuning trigger")
            .center();
        // Click Fine tuning to open it and focus the trigger, then Tab into the Hue slider.
        cx.simulate_click(trigger, gpui::Modifiers::none());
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
            events
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .cloned()
                .collect::<Vec<_>>()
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
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
        });
        redraw(cx);
        // Tab order from hex field: Cancel -> Done -> swatch grid.
        for _ in 0..3 {
            cx.update(|window, cx| window.focus_next(cx));
            redraw(cx);
        }
        assert!(
            cx.update(|window, cx| host.read(cx).picker.read(cx).grid_focus.is_focused(window)),
            "Tab from hex field must reach the swatch grid after Cancel and Done"
        );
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
    fn tab_leaving_swatches_clears_focus_ring_and_active_descendant(cx: &mut TestAppContext) {
        let (host, cx, _) = setup(Some("#3b82f6"), cx);
        cx.simulate_accessibility_activation();
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| picker.update(cx, |p, cx| p.focus_hex_input(window, cx)));
        redraw(cx);
        // Tab: hex -> Cancel -> Done -> swatch grid.
        for _ in 0..3 {
            cx.update(|window, cx| window.focus_next(cx));
            redraw(cx);
        }
        cx.simulate_keystrokes("right");
        redraw(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(picker.read(cx).grid_focus.is_focused(window));
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let active = tree["active_descendant_focus"]
                .as_str()
                .expect("focused swatch must be active descendant while grid holds focus");
            assert_eq!(tree["nodes"][active]["aria"]["role"], "RadioButton");
        });

        // Tab away from swatches (to Fine tuning): ring, active_descendant, and arrow preview clear.
        cx.update(|window, cx| window.focus_next(cx));
        redraw(cx);
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(!picker.read(cx).grid_focus.is_focused(window));
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            assert!(
                tree["active_descendant_focus"].is_null(),
                "stale active_descendant must clear when Tab leaves swatches: {tree}"
            );
            assert_eq!(picker.read(cx).preview(), Some("#3b82f6"));
        });
    }

    #[gpui::test]
    fn arrow_key_browsing_never_commits_on_outside_click(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#3b82f6"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| {
            let grid = picker.read(cx).grid_focus.clone();
            window.focus(&grid, cx);
        });
        redraw(cx);
        cx.simulate_keystrokes("right");
        redraw(cx);
        cx.simulate_keystrokes("down");
        redraw(cx);
        cx.run_until_parked();
        cx.read(|cx| {
            let p = picker.read(cx);
            assert_ne!(p.preview(), Some("#3b82f6"), "arrow move should preview");
            assert_eq!(
                p.hex_field.read(cx).text(),
                "#3b82f6",
                "arrow browsing must not write into the hex field"
            );
            assert_eq!(p.typed(cx), None);
        });
        let chosen = cx.update(|window, cx| picker.update(cx, |p, cx| p.commit_value(window, cx)));
        assert_eq!(
            chosen, None,
            "outside click after arrow browsing must not commit"
        );
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
    }

    #[gpui::test]
    fn ime_composition_in_hex_field_is_not_committed(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;

        let (host, cx, _) = setup(Some("#3b82f6"), cx);
        let picker = cx.read(|cx| host.read(cx).picker.clone());
        cx.update(|window, cx| {
            picker.update(cx, |p, cx| p.focus_hex_input(window, cx));
            let field = picker.read(cx).hex_field.clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(Some(0..7), "#11aa22", None, window, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let p = picker.read(cx);
            assert!(p.hex_field.read(cx).is_composing());
            assert_eq!(p.typed(cx), None, "IME composition must not report typed()");
        });
        cx.update(|window, cx| {
            assert!(!picker.update(cx, |p, cx| p.commit_hex_input(window, cx)));
        });
        let chosen = cx.update(|window, cx| picker.update(cx, |p, cx| p.commit_value(window, cx)));
        assert_eq!(
            chosen, None,
            "IME composition must not commit on blur or close"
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
            let fresh = ColorPicker::new(Some("#3b82f6"), Vec::new(), window, cx);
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
}
