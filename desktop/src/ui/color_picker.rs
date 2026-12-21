//! A colour picker for arbitrary `#rrggbb` annotation colours on the component
//! library's [`ColorPickerState`], [`Input`] and [`Slider`] primitives.
//!
//! Feature code keeps an `Entity<ColorPicker>`, renders it with [`color_picker`]
//! using localized [`ColorPickerLabels`], and subscribes to [`ColorChanged`] for
//! live preview updates, [`ColorCommitted`] for the single undoable commit, and
//! [`ColorCancelled`] for Escape / Cancel dismissal.

use crate::ui::tokens::{
    ANNOTATION_COLOR_CONTROL_SIZE, CONTROL_RADIUS, RADIUS_SM, SPACE_2XL, SPACE_3XS, SPACE_SM,
    SPACE_XL, SPACE_XS,
};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Rgba, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, hsla, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Colorize as _, Sizable as _,
    color_picker::ColorPickerState,
    input::{Input, InputEvent},
    slider::{Slider, SliderEvent, SliderState},
};

/// Live `#rrggbb` preview update while typing a valid hex colour, hovering a
/// palette swatch, or dragging an HSL slider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorChanged(pub String);

/// Single undoable commit of a lowercase `#rrggbb` colour (swatch activation,
/// valid hex Enter/Apply, or slider release).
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

/// Parses a strict `#rrggbb` string (leading `#` + 6 hex digits) into lowercase `#rrggbb`.
pub fn normalize_rrggbb(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_ascii_lowercase()))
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
    state: Entity<ColorPickerState>,
    value: Option<String>,
    preview: Option<String>,
    invalid: bool,
    /// Currently highlighted `(col, row)` in the swatch grid for keyboard navigation.
    swatch_cursor: Option<(usize, usize)>,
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
        let initial_hsla = initial_hex.as_deref().and_then(parse_rrggbb);
        cx.new(|cx| {
            let focus = cx.focus_handle();
            let state = cx.new(|cx| {
                let mut base = ColorPickerState::new(window, cx);
                if let Some(color) = initial_hsla {
                    base = base.default_value(color);
                }
                base
            });
            state.update(cx, |s, cx| s.sync_pending_value(window, cx));
            let hex_input = state.read(cx).hex_input().clone();
            if let Some(hex) = &initial_hex {
                hex_input.update(cx, |input, cx| input.set_value(hex.clone(), window, cx));
            }
            let sliders = state.read(cx).sliders().clone();

            let mut subscriptions = vec![cx.subscribe_in(
                &hex_input,
                window,
                |this: &mut Self, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        if let Some(hex) = normalize_rrggbb(&text) {
                            this.invalid = false;
                            if this.preview.as_deref() != Some(hex.as_str()) {
                                this.preview = Some(hex.clone());
                                cx.emit(ColorChanged(hex));
                            }
                            cx.notify();
                        } else if this.invalid && text.is_empty() {
                            this.invalid = false;
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        this.commit_hex_input(window, cx);
                    }
                    _ => {}
                },
            )];

            for slider in [
                sliders.hue().clone(),
                sliders.saturation().clone(),
                sliders.lightness().clone(),
            ] {
                subscriptions.push(cx.subscribe_in(
                    &slider,
                    window,
                    |this: &mut Self, _, event: &SliderEvent, window, cx| {
                        let color = this.read_hsl_color(cx);
                        let hex = format_rrggbb(color);
                        this.invalid = false;
                        this.preview = Some(hex.clone());
                        let hex_input = this.state.read(cx).hex_input().clone();
                        hex_input.update(cx, |input, cx| {
                            if input.value().as_str() != hex {
                                input.set_value(hex.clone(), window, cx);
                            }
                        });
                        match event {
                            SliderEvent::Change(_) => {
                                cx.emit(ColorChanged(hex));
                            }
                            SliderEvent::Release(_) => {
                                this.value = Some(hex.clone());
                                cx.emit(ColorChanged(hex.clone()));
                                cx.emit(ColorCommitted(hex));
                            }
                        }
                        cx.notify();
                    },
                ));
            }

            Self {
                focus,
                state,
                value: initial_hex.clone(),
                preview: initial_hex,
                invalid: false,
                swatch_cursor: None,
                _subscriptions: subscriptions,
            }
        })
    }

    /// The last committed lowercase `#rrggbb` value.
    #[allow(dead_code)]
    pub fn value(&self) -> Option<&str> {
        self.value.as_deref()
    }

    /// The currently previewed lowercase `#rrggbb` value.
    pub fn preview(&self) -> Option<&str> {
        self.preview.as_deref().or(self.value.as_deref())
    }

    /// Whether the last Enter/Apply attempt had a non-`#rrggbb` string.
    #[allow(dead_code)]
    pub fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Replaces the displayed value externally without emitting events.
    #[allow(dead_code)]
    pub fn set_value(&mut self, hex: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let normalized = hex.and_then(normalize_rrggbb);
        self.value = normalized.clone();
        self.preview = normalized.clone();
        self.invalid = false;
        match normalized.as_deref().and_then(parse_rrggbb) {
            Some(color) => {
                self.state
                    .update(cx, |state, cx| state.set_value(color, window, cx));
                if let Some(hex) = &self.value {
                    let hex_input = self.state.read(cx).hex_input().clone();
                    hex_input.update(cx, |input, cx| input.set_value(hex.clone(), window, cx));
                }
            }
            None => {
                self.state
                    .update(cx, |state, cx| state.clear_value(window, cx));
            }
        }
        cx.notify();
    }

    /// Focuses the `#rrggbb` text input and selects its current contents so typing
    /// replaces it immediately.
    pub fn focus_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.state.read(cx).hex_input().clone();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    /// Attempts to commit the current hex input; returns `true` on valid `#rrggbb`.
    pub fn commit_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let raw = self.state.read(cx).hex_input().read(cx).value().to_string();
        let Some(hex) = normalize_rrggbb(&raw) else {
            self.invalid = true;
            let input = self.state.read(cx).hex_input().clone();
            input.update(cx, |input, cx| input.select_all(window, cx));
            cx.notify();
            return false;
        };
        let color = parse_rrggbb(&hex).expect("normalized #rrggbb parses");
        self.commit_color(color, hex, window, cx);
        true
    }

    /// Dismisses without committing.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.invalid = false;
        cx.emit(ColorCancelled);
        cx.notify();
    }

    fn commit_color(
        &mut self,
        color: Hsla,
        hex: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalid = false;
        self.value = Some(hex.clone());
        self.preview = Some(hex.clone());
        self.state
            .update(cx, |state, cx| state.set_value(color, window, cx));
        let hex_input = self.state.read(cx).hex_input().clone();
        hex_input.update(cx, |input, cx| input.set_value(hex.clone(), window, cx));
        cx.emit(ColorChanged(hex.clone()));
        cx.emit(ColorCommitted(hex));
        cx.notify();
    }

    fn preview_swatch(&mut self, color: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        let hex = format_rrggbb(color);
        if self.preview.as_deref() == Some(hex.as_str()) {
            return;
        }
        self.invalid = false;
        self.preview = Some(hex.clone());
        self.state
            .update(cx, |state, cx| state.preview_color(color, window, cx));
        let hex_input = self.state.read(cx).hex_input().clone();
        hex_input.update(cx, |input, cx| input.set_value(hex.clone(), window, cx));
        cx.emit(ColorChanged(hex));
        cx.notify();
    }

    fn read_hsl_color(&self, cx: &App) -> Hsla {
        let sliders = self.state.read(cx).sliders();
        hsla(
            sliders.hue().read(cx).value().end(),
            sliders.saturation().read(cx).value().end(),
            sliders.lightness().read(cx).value().end(),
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
        let color = rows[next_col][next_row];
        self.preview_swatch(color, window, cx);
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let hex_focused = self
            .state
            .read(cx)
            .hex_input()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        match event.keystroke.key.as_str() {
            "escape" if !m.shift => {
                cx.stop_propagation();
                self.cancel(cx);
            }
            "left" if !hex_focused => {
                cx.stop_propagation();
                self.step_swatch(-1, 0, window, cx);
            }
            "right" if !hex_focused => {
                cx.stop_propagation();
                self.step_swatch(1, 0, window, cx);
            }
            "up" if !hex_focused => {
                cx.stop_propagation();
                self.step_swatch(0, -1, window, cx);
            }
            "down" if !hex_focused => {
                cx.stop_propagation();
                self.step_swatch(0, 1, window, cx);
            }
            "enter" | "space" if !hex_focused => {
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
    slider_state: &Entity<SliderState>,
    stops: Vec<Hsla>,
    readout: String,
    label: SharedString,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let border = theme.border;
    let transparent = theme.transparent;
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
                .child(
                    Slider::new(slider_state)
                        .accessibility_label(label)
                        .flex_1()
                        .bg(transparent)
                        .text_color(thumb),
                ),
        )
        .child(div().w(px(34.0)).text_xs().text_color(muted).child(readout))
}

/// Renders the `#rrggbb` colour picker panel with live preview, hex field,
/// palette swatch grid, HSL sliders, and caller-supplied localized actions.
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
    let preview_hex = read.preview().map(str::to_owned);
    let preview_hsla = preview_hex
        .as_deref()
        .and_then(parse_rrggbb)
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 1.0));
    let swatch_cursor = read.swatch_cursor;
    let hex_input = read.state.read(cx).hex_input().clone();
    let sliders = read.state.read(cx).sliders().clone();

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
    let picker_cancel = picker.clone();
    let picker_apply = picker.clone();

    let mut grid = div().flex().flex_col().gap(px(SPACE_XS));
    for row_ix in 0..depth {
        let mut line = div().flex().items_center().gap(px(SPACE_XS));
        for (col_ix, scale) in rows.iter().enumerate() {
            let color = scale[row_ix];
            let hex = format_rrggbb(color);
            let is_selected = preview_hex.as_deref() == Some(hex.as_str())
                || swatch_cursor == Some((col_ix, row_ix));
            let picker_click = picker.clone();
            let hex_click = hex.clone();
            let picker_hover = picker.clone();
            line = line.child(
                div()
                    .id(SharedString::from(format!(
                        "color-picker-swatch-{col_ix}-{row_ix}"
                    )))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{} {hex}", labels.label)))
                    .aria_selected(is_selected)
                    .size(px(18.0))
                    .rounded(px(RADIUS_SM))
                    .bg(color)
                    .border_2()
                    .border_color(if is_selected { fg } else { color.darken(0.12) })
                    .cursor_pointer()
                    .on_hover(move |entered, window, cx| {
                        if *entered {
                            picker_hover.update(cx, |p, cx| p.preview_swatch(color, window, cx));
                        }
                    })
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default();
                    })
                    .on_click(move |_: &ClickEvent, window, cx| {
                        picker_click.update(cx, |p, cx| {
                            p.swatch_cursor = Some((col_ix, row_ix));
                            p.commit_color(color, hex_click.clone(), window, cx);
                        });
                    }),
            );
        }
        grid = grid.child(line);
    }

    div()
        .id("ui-color-picker")
        .role(Role::Group)
        .aria_label(labels.label.clone())
        .track_focus(&focus)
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
        // Top row: label, swatch preview, #rrggbb input, Cancel, Apply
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
                        .when_some(preview_hex.as_deref().and_then(parse_rrggbb), |s, color| {
                            s.bg(color)
                        }),
                )
                .child(
                    div()
                        .w(px(96.0))
                        .rounded(px(CONTROL_RADIUS))
                        .when(invalid, |s| s.border_1().border_color(danger))
                        .child(Input::new(&hex_input).small()),
                )
                .child(
                    div()
                        .id("color-picker-cancel")
                        .role(Role::Button)
                        .aria_label(labels.cancel.clone())
                        .cursor_pointer()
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
                        .cursor_pointer()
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
        // Compact HSL sliders
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(SPACE_3XS))
                .child(hsl_slider_row(
                    "H",
                    sliders.hue(),
                    hue_stops,
                    format!("{:.0}°", preview_hsla.h * 360.0),
                    SharedString::from(format!("{} H", labels.label)),
                    cx,
                ))
                .child(hsl_slider_row(
                    "S",
                    sliders.saturation(),
                    sat_stops,
                    format!("{:.0}%", preview_hsla.s * 100.0),
                    SharedString::from(format!("{} S", labels.label)),
                    cx,
                ))
                .child(hsl_slider_row(
                    "L",
                    sliders.lightness(),
                    lit_stops,
                    format!("{:.0}%", preview_hsla.l * 100.0),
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
    }

    impl gpui::Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().child(color_picker(
                &self.picker,
                ColorPickerLabels {
                    label: "Fill color".into(),
                    apply: "Done".into(),
                    cancel: "Cancel".into(),
                },
                cx,
            ))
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
            Host { picker }
        });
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
            cx.read(|cx| host.read(cx).picker.read(cx).value().map(str::to_owned)),
            Some("#09a570".into())
        );
        assert!(
            seen.borrow()
                .iter()
                .filter(|e| e.starts_with("committed:"))
                .eq(["committed:#09a570"])
        );

        // External set_value updates display without emitting events.
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            let picker = host.read(cx).picker.clone();
            picker.update(cx, |p, cx| p.set_value(Some("#112233"), window, cx));
        });
        assert_eq!(
            cx.read(|cx| host.read(cx).picker.read(cx).value().map(str::to_owned)),
            Some("#112233".into())
        );
        assert!(seen.borrow().is_empty());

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
        assert!(cx.read(|cx| host.read(cx).picker.read(cx).is_invalid()));
        assert!(seen.borrow().iter().all(|e| !e.starts_with("committed:")));
        redraw(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["cancelled"]);
    }

    #[gpui::test]
    fn slider_step_emits_live_change_and_single_commit_on_release(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(Some("#ff0000"), cx);
        let hue = cx.read(|cx| {
            host.read(cx)
                .picker
                .read(cx)
                .state
                .read(cx)
                .sliders()
                .hue()
                .clone()
        });
        cx.update(|window, cx| {
            hue.update(cx, |s, cx| s.step_thumb(false, 0.25, window, cx));
        });
        cx.run_until_parked();
        let events = seen.borrow().clone();
        let commits: Vec<_> = events
            .iter()
            .filter(|e| e.starts_with("committed:"))
            .collect();
        assert_eq!(commits.len(), 1, "expected single commit, got {events:?}");
        assert!(
            events.iter().any(|e| e.starts_with("changed:")),
            "expected live changed event, got {events:?}"
        );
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
}
