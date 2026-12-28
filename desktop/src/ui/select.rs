#![allow(dead_code)] // Track D wires ui::Select into settings_page.rs.
//! Dropdown select: Stable's `AppSelect` with optional leading icons (Phosphor
//! icons or circular locale flags matching Stable's `circle-flags` set).
//!
//! Feature code keeps an `Entity<Select<T>>`, renders it with [`select`] and
//! subscribes to [`SelectChanged<T>`]. Pure GPUI + `ui::tokens` (no
//! `gpui_component::select` or `Input`, keeping `gdiplus.dll` out of the
//! Windows executable).
use super::tokens::{
    CONTROL_HEIGHT_SM, CONTROL_HEIGHT_XS, CONTROL_ICON_SM, CONTROL_RADIUS, DROP_INDICATOR_HEIGHT,
    FOCUS_RING_WIDTH, FONT_SIZE_XS, ICON_SIZE_SM, LINE_HEIGHT_TEXT, OPACITY_DISABLED,
    SELECT_CONTENT_MAX_HEIGHT, SPACE_3XL, SPACE_6XL, SPACE_9XL, SPACE_LG, SPACE_SM, TEXT_SIZE_BODY,
    TEXT_SIZE_BODY_SM,
};
use crate::shell::{settings::Settings, theme::Theme};
use crate::ui::{ControlStates as _, Held};
use gpui::{
    AnyElement, App, AppContext as _, AvailableSpace, Bounds, BoxShadow, ClickEvent, Context,
    ElementId, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, PathBuilder, Pixels, Point, RenderOnce,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, canvas, deferred,
    div, point, prelude::FluentBuilder, px, relative, rgb, size, svg,
};
use std::{cell::Cell, rc::Rc};

const POPOVER_PRIORITY: usize = 100;
const POPOVER_MARGIN: f32 = 8.;
/// How far the pointer may slip in the click that opens the list.
const OPENING_CLICK_SLOP: f32 = 10.;

/// Leading icon shown inside a [`Select`] trigger and its dropdown rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectIcon {
    /// A monochrome Phosphor icon (`"ph:..."`).
    Icon(&'static str),
    /// Circular flag badge matching Stable's `circle-flags` language selector
    /// (`"en"`, `"ru"`, `"fr"`, `"de"`, `"es"`, `"it"`, `"pt"`, `"pt-BR"`, `"nl"`).
    LocaleFlag(&'static str),
}

/// One option inside [`Select<T>`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption<T> {
    pub value: T,
    pub label: SharedString,
    /// Where the label comes from, after it on the same line.
    pub note: Option<SharedString>,
    pub description: Option<SharedString>,
    pub icon: Option<SelectIcon>,
    pub disabled: bool,
}

impl<T> SelectOption<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            note: None,
            description: None,
            icon: None,
            disabled: false,
        }
    }

    /// Adds a note that gives way in a narrow control. The label then wraps and is never cut.
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Everything the option says, for a reader who hears it.
    fn spoken(&self) -> SharedString {
        match &self.note {
            Some(note) => format!("{} · {note}", self.label).into(),
            None => self.label.clone(),
        }
    }

    /// The label and its note as the control and its list show them.
    fn text(&self, id: &ElementId, whole: bool, theme: &Theme, scale: f32) -> gpui::Div {
        let Some(note) = &self.note else {
            return div()
                .when_else(
                    whole,
                    |el| el.min_w_0().whitespace_normal(),
                    |el| el.truncate(),
                )
                .child(self.label.clone());
        };
        let id = id.clone();
        div()
            .flex()
            .items_center()
            .gap(px(SPACE_SM * scale))
            .child(
                div()
                    .debug_selector(move || format!("{id}-value"))
                    .flex_none()
                    .max_w_full()
                    .whitespace_normal()
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted)
                    .child(format!("· {note}")),
            )
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn icon(mut self, icon: SelectIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Emitted when the user picks an option from [`Select<T>`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectChanged<T>(pub T);

/// Owned state for a dropdown select control.
pub struct Select<T: Clone + PartialEq + 'static> {
    options: Vec<SelectOption<T>>,
    selected: Option<T>,
    open: bool,
    highlighted: Option<usize>,
    trigger_focus: FocusHandle,
    list_focus: FocusHandle,
    scroll: ScrollHandle,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the press that opened the list went down, until its release.
    pressed_at: Option<Point<Pixels>>,
}

impl<T: Clone + PartialEq + 'static> EventEmitter<SelectChanged<T>> for Select<T> {}

impl<T: Clone + PartialEq + 'static> Focusable for Select<T> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.trigger_focus.clone()
    }
}

impl<T: Clone + PartialEq + 'static> Select<T> {
    pub fn new(options: Vec<SelectOption<T>>, selected: Option<T>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            options,
            selected,
            open: false,
            highlighted: None,
            trigger_focus: cx.focus_handle().tab_stop(true),
            list_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            pressed_at: None,
        })
    }

    pub fn selected(&self) -> Option<&T> {
        self.selected.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn trigger_bounds(&self) -> Bounds<Pixels> {
        self.trigger_bounds.get()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Updates the selected value programmatically without emitting [`SelectChanged`].
    pub fn set_selected(&mut self, value: Option<T>, cx: &mut Context<Self>) {
        if self.selected != value {
            self.selected = value;
            cx.notify();
        }
    }

    /// Replaces the option list (e.g. after a locale change) while keeping selection.
    pub fn set_options(&mut self, options: Vec<SelectOption<T>>, cx: &mut Context<Self>) {
        self.options = options;
        if let Some(ix) = self.highlighted
            && ix >= self.options.len()
        {
            self.highlighted = self.first_enabled();
        }
        cx.notify();
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            return;
        }
        self.open = true;
        self.highlighted = self.selected_index().or_else(|| self.first_enabled());
        if let Some(ix) = self.highlighted {
            self.scroll.scroll_to_item(ix);
        }
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    pub fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.highlighted = None;
        if restore_focus {
            window.focus(&self.trigger_focus, cx);
        }
        cx.notify();
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(true, window, cx);
        } else {
            self.open(window, cx);
        }
    }

    /// Whether a release at `at` only ends the click that opened the list.
    fn ends_opening_click(&self, at: Point<Pixels>) -> bool {
        self.pressed_at.is_some_and(|from| {
            (at.x - from.x).abs() <= px(OPENING_CLICK_SLOP)
                && (at.y - from.y).abs() <= px(OPENING_CLICK_SLOP)
        })
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.options
            .iter()
            .position(|o| !o.disabled && &o.value == selected)
    }

    fn first_enabled(&self) -> Option<usize> {
        self.options.iter().position(|o| !o.disabled)
    }

    fn last_enabled(&self) -> Option<usize> {
        self.options.iter().rposition(|o| !o.disabled)
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.options.is_empty() {
            return;
        }
        let len = self.options.len();
        let start = self
            .highlighted
            .or_else(|| self.selected_index())
            .unwrap_or(0);
        for step in 1..=len {
            let idx = ((start as isize + delta * step as isize).rem_euclid(len as isize)) as usize;
            if !self.options[idx].disabled {
                self.highlighted = Some(idx);
                self.scroll.scroll_to_item(idx);
                cx.notify();
                return;
            }
        }
    }

    pub fn cycle(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.step(delta, cx);
        if let Some(index) = self.highlighted {
            self.choose_index(index, window, cx);
        }
    }

    fn choose_index(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(option) = self.options.get(ix) else {
            return;
        };
        if option.disabled {
            return;
        }
        let value = option.value.clone();
        self.selected = Some(value.clone());
        self.open = false;
        self.highlighted = None;
        window.focus(&self.trigger_focus, cx);
        cx.emit(SelectChanged(value));
        cx.notify();
    }

    fn selected_option(&self) -> Option<&SelectOption<T>> {
        let selected = self.selected.as_ref()?;
        self.options.iter().find(|o| &o.value == selected)
    }
}

/// Renders a [`Select<T>`] trigger and its anchored dropdown popover.
pub fn select<T: Clone + PartialEq + 'static>(
    entity: &Entity<Select<T>>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    _cx: &App,
) -> SelectElement<T> {
    SelectElement {
        entity: entity.clone(),
        id: id.into(),
        label: label.into(),
        aria_description: None,
        placeholder: None,
        disabled: false,
        compact: false,
        fit_content: false,
        borderless: false,
        whole_label: false,
        reserve_label_height: false,
    }
}

/// Builder element returned by [`select`].
#[derive(IntoElement)]
pub struct SelectElement<T: Clone + PartialEq + 'static> {
    entity: Entity<Select<T>>,
    id: ElementId,
    label: SharedString,
    aria_description: Option<SharedString>,
    placeholder: Option<SharedString>,
    disabled: bool,
    compact: bool,
    fit_content: bool,
    borderless: bool,
    whole_label: bool,
    reserve_label_height: bool,
}

impl<T: Clone + PartialEq + 'static> SelectElement<T> {
    /// Wraps a long label in the control and its list instead of cutting it.
    pub fn whole_label(mut self) -> Self {
        self.whole_label = true;
        self
    }

    /// Keep the following controls still when choosing a longer or shorter label.
    pub fn reserve_label_height(mut self) -> Self {
        self.reserve_label_height = true;
        self.whole_label()
    }

    /// Sets `aria_description` on the combobox trigger (for example, an adjacent helper note).
    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.aria_description = Some(description.into());
        self
    }

    /// Stable's `size="xs"` trigger, for dense sidebar forms.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub fn fit_content(mut self) -> Self {
        self.fit_content = true;
        self
    }

    /// Borderless, right-aligned inline trigger (`OcrSettingRow.vue`'s `.ocr-choice`):
    /// transparent surface, no box border, muted caret at the trailing edge, and
    /// hover/focus cues that never shift layout.
    #[allow(dead_code)]
    pub fn borderless(mut self) -> Self {
        self.borderless = true;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<T: Clone + PartialEq + 'static> RenderOnce for SelectElement<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);

        let read = self.entity.read(cx);
        let is_open = read.open && !self.disabled;
        let trigger_focus = read.trigger_focus.clone().tab_stop(!self.disabled);
        let list_focus = read.list_focus.clone();
        let trigger_bounds_cell = read.trigger_bounds.clone();
        let trigger_bounds = trigger_bounds_cell.get();
        let scroll = read.scroll.clone();
        let highlighted = read.highlighted;
        let selected_opt = read.selected_option().cloned();
        let options = read.options.clone();
        let selected_val = read.selected.clone();

        let focused = trigger_focus.is_focused(window);
        let disabled = self.disabled;
        let click_entity = self.entity.clone();
        let press_entity = self.entity.clone();
        let key_entity = self.entity.clone();
        let probe_bounds = trigger_bounds_cell.clone();

        let (display_text, is_placeholder) = match &selected_opt {
            Some(opt) => (opt.label.clone(), false),
            None => (
                self.placeholder
                    .clone()
                    .unwrap_or_else(|| SharedString::from("\u{00a0}")),
                true,
            ),
        };

        let spoken = selected_opt
            .as_ref()
            .map_or_else(|| display_text.clone(), SelectOption::spoken);
        let noted = selected_opt.as_ref().filter(|opt| opt.note.is_some());

        let borderless = self.borderless;
        let held = if is_open { Held::Open } else { Held::Off };
        let mut trigger = div()
            .id(self.id.clone())
            .role(Role::ComboBox)
            .aria_label(self.label.clone())
            .when_some(self.aria_description.clone(), |el, desc| {
                el.aria_description(desc)
            })
            .when(!is_placeholder, |el| el.aria_value(spoken))
            .aria_expanded(is_open)
            .track_focus(&trigger_focus)
            .relative()
            .flex()
            .items_center()
            .when_else(
                borderless,
                |el| {
                    el.justify_end()
                        .min_h(px(CONTROL_HEIGHT_SM * scale))
                        .px(px(0.))
                        .py(px(SPACE_3XL * scale))
                        .gap(px(SPACE_9XL * scale))
                        .rounded(px(CONTROL_RADIUS))
                        .when(focused && !disabled, |el| {
                            el.shadow(vec![BoxShadow {
                                color: theme.primary,
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(0.),
                                spread_radius: px(DROP_INDICATOR_HEIGHT * scale),
                                inset: true,
                            }])
                        })
                        .when(!disabled, |el| el.control_states(theme.raised, held))
                },
                |el| {
                    el.when(!self.fit_content, |el| el.w_full())
                        .min_h(px(if self.compact {
                            CONTROL_HEIGHT_XS * scale
                        } else {
                            CONTROL_HEIGHT_SM * scale
                        }))
                        .px(px(if self.compact && self.fit_content {
                            SPACE_3XL
                        } else {
                            SPACE_6XL
                        } * scale))
                        .py(px(if self.compact { 0. } else { SPACE_SM * scale }))
                        .gap(px(if self.compact && self.fit_content {
                            SPACE_SM
                        } else {
                            SPACE_3XL
                        } * scale))
                        .rounded(px(CONTROL_RADIUS))
                        .bg(theme.chrome)
                        .border_1()
                        .border_color(if focused || is_open {
                            theme.primary
                        } else {
                            theme.strong_border
                        })
                        .when(focused && !disabled, |el| {
                            el.shadow(vec![BoxShadow {
                                color: theme.primary.opacity(0.25),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(0.),
                                spread_radius: px(FOCUS_RING_WIDTH),
                                inset: false,
                            }])
                        })
                        .when(!disabled, |el| el.control_states(theme.raised, held))
                },
            )
            .when(disabled, |el| {
                el.opacity(OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            // Stable's select opens on the press, before the release.
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if disabled {
                    return;
                }
                window.prevent_default();
                press_entity.update(cx, |this, cx| {
                    this.toggle(window, cx);
                    this.pressed_at = this.open.then_some(event.position);
                });
            })
            .on_click(move |event, window, cx| {
                if disabled || !matches!(event, ClickEvent::Keyboard(_)) {
                    return;
                }
                click_entity.update(cx, |this, cx| this.toggle(window, cx));
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if disabled {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "enter" | "space" | "down" | "up" => {
                        cx.stop_propagation();
                        key_entity.update(cx, |this, cx| this.open(window, cx));
                    }
                    _ => {}
                }
            });

        if let Some(icon) = selected_opt.as_ref().and_then(|o| o.icon.as_ref()) {
            trigger = trigger.child(render_icon(icon, theme, scale));
        }

        trigger = trigger
            .child(
                div()
                    .min_w_0()
                    .when_else(
                        borderless,
                        |el| {
                            el.text_right()
                                .whitespace_normal()
                                .text_size(px(TEXT_SIZE_BODY * scale))
                        },
                        |el| {
                            el.when_else(
                                self.fit_content && !self.whole_label,
                                |el| el.whitespace_nowrap(),
                                |el| {
                                    el.flex_1()
                                        .when(noted.is_none() && !self.whole_label, |el| {
                                            el.truncate()
                                        })
                                },
                            )
                            .text_size(px(if self.compact {
                                FONT_SIZE_XS
                            } else {
                                TEXT_SIZE_BODY_SM
                            } * scale))
                            .line_height(relative(LINE_HEIGHT_TEXT))
                        },
                    )
                    .text_color(if is_placeholder {
                        theme.dimmed
                    } else {
                        theme.strong
                    })
                    .map(|el| match noted {
                        Some(opt) => el.child(opt.text(&self.id, true, &theme, scale)),
                        None if self.reserve_label_height => el
                            .grid()
                            .grid_cols(1)
                            .items_center()
                            .children(options.iter().map(|opt| {
                                div()
                                    .col_start(1)
                                    .row_start(1)
                                    .invisible()
                                    .child(opt.label.clone())
                            }))
                            .child(div().col_start(1).row_start(1).child(display_text.clone())),
                        None => el.child(display_text.clone()),
                    }),
            )
            .child(
                svg()
                    .path("ph:caret-down")
                    .size(px(if borderless {
                        ICON_SIZE_SM * scale
                    } else {
                        CONTROL_ICON_SM * scale
                    }))
                    .flex_none()
                    .text_color(if borderless {
                        theme.muted
                    } else {
                        theme.dimmed
                    }),
            )
            .child(
                canvas(
                    move |bounds, _, _| probe_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        let mut wrapper = div()
            .relative()
            .when(!borderless && !self.fit_content, |el| el.w_full())
            .when(self.fit_content, |el| el.max_w_full())
            .child(trigger);

        if is_open {
            let popup_width = trigger_bounds.size.width.max(px(160. * scale));
            let dismiss_entity = self.entity.clone();
            let dismiss_trigger_bounds = trigger_bounds_cell.clone();
            let list_key_entity = self.entity.clone();
            let release_entity = self.entity.clone();
            let release_out_entity = self.entity.clone();

            let wrap_rows = self.whole_label;
            let mut list = div()
                .id((self.id.clone(), "listbox-scroll"))
                .when(wrap_rows, |el| el.w_full().min_w_0())
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .p(px(SPACE_SM * scale))
                .gap(px((2. * scale).round()));

            for (ix, opt) in options.iter().enumerate() {
                let is_selected = selected_val.as_ref() == Some(&opt.value);
                let is_highlighted = highlighted == Some(ix);
                let opt_disabled = opt.disabled;
                let choose_entity = self.entity.clone();
                let release_entity = self.entity.clone();
                let hover_entity = self.entity.clone();

                let align_first_line = wrap_rows || opt.description.is_some();
                let vertical_pad = if align_first_line {
                    (((CONTROL_HEIGHT_SM - TEXT_SIZE_BODY_SM * LINE_HEIGHT_TEXT) * 0.5)
                        .max(SPACE_SM))
                        * scale
                } else {
                    SPACE_SM * scale
                };
                let check_id = self.id.clone();
                let mut row = div()
                    .id((self.id.clone(), SharedString::from(ix.to_string())))
                    .when(wrap_rows, |el| el.w_full().min_w_0())
                    .role(Role::ListBoxOption)
                    .aria_label(opt.spoken())
                    .aria_selected(is_selected)
                    .when(is_highlighted && !opt_disabled, |el| {
                        el.aria_active_descendant()
                    })
                    .flex()
                    .when_else(
                        align_first_line,
                        |el| el.items_start(),
                        |el| el.items_center(),
                    )
                    .gap(px(SPACE_LG * scale))
                    .min_h(px(CONTROL_HEIGHT_SM * scale))
                    .px(px(SPACE_3XL * scale))
                    .py(px(vertical_pad))
                    .rounded(px(CONTROL_RADIUS - 1.))
                    .when(is_highlighted && !opt_disabled, |el| {
                        el.bg(theme.raised.hover)
                    })
                    .when(opt_disabled, |el| el.opacity(OPACITY_DISABLED))
                    .when(!opt_disabled, |el| el.control_states(theme.raised, false))
                    .on_hover(move |entered, _, cx| {
                        if *entered && !opt_disabled {
                            hover_entity.update(cx, |this, cx| {
                                if this.highlighted != Some(ix) {
                                    this.highlighted = Some(ix);
                                    cx.notify();
                                }
                            });
                        }
                    })
                    // Like Stable, the release picks, so one press can open, drag and choose.
                    .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                        release_entity.update(cx, |this, cx| {
                            if !opt_disabled && !this.ends_opening_click(event.position) {
                                this.choose_index(ix, window, cx);
                            }
                        });
                    })
                    .on_click(move |event, window, cx| {
                        if opt_disabled || !matches!(event, ClickEvent::Keyboard(_)) {
                            return;
                        }
                        choose_entity.update(cx, |this, cx| this.choose_index(ix, window, cx));
                    })
                    // Every row keeps the leading check's room, so options align under one column
                    // and selecting never resizes the list.
                    .child(
                        div()
                            .debug_selector(move || format!("{check_id}-option-{ix}-check"))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_none()
                            .w(px(CONTROL_ICON_SM * scale))
                            .h(px((TEXT_SIZE_BODY_SM * LINE_HEIGHT_TEXT * scale).round()))
                            .child(
                                svg()
                                    .path("ph:check")
                                    .size(px(CONTROL_ICON_SM * scale))
                                    .text_color(theme.primary)
                                    .when(!is_selected, |check| check.invisible()),
                            ),
                    );

                if let Some(icon) = &opt.icon {
                    row = row.child(render_icon(icon, theme, scale));
                }

                let mut text_col = div().flex().flex_col().flex_1().min_w_0().child(
                    opt.text(
                        &(self.id.clone(), "option").into(),
                        self.whole_label,
                        &theme,
                        scale,
                    )
                    .text_size(px(TEXT_SIZE_BODY_SM * scale))
                    .line_height(relative(LINE_HEIGHT_TEXT))
                    .font_weight(if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if opt_disabled {
                        theme.muted
                    } else if is_highlighted {
                        theme.strong
                    } else {
                        theme.text
                    }),
                );

                if let Some(desc) = &opt.description {
                    text_col = text_col.child(
                        div()
                            .min_w_0()
                            .mt(px((2. * scale).round()))
                            .when_else(wrap_rows, |el| el.whitespace_normal(), |el| el.truncate())
                            .text_size(px(FONT_SIZE_XS * scale))
                            .line_height(relative(LINE_HEIGHT_TEXT))
                            .text_color(theme.muted)
                            .child(desc.clone()),
                    );
                }

                row = row.child(text_col);

                list = list.child(row);
            }

            let panel_id = self.id.clone();
            let panel_label = self.label;
            wrapper = wrapper.child(
                deferred(
                    canvas(
                        move |_, window, cx| {
                            // GPUI's anchored element tests against the raw viewport,
                            // which includes the client-side window shadow.
                            let viewport = window.viewport_size();
                            let frame = gpui_component::window_paddings(window);
                            let margin = px(POPOVER_MARGIN);
                            let max_width =
                                (viewport.width - frame.left - frame.right - margin * 2.)
                                    .max(px(0.));
                            let max_height =
                                (viewport.height - frame.top - frame.bottom - margin * 2.)
                                    .max(px(0.));
                            // Keep the 1 px outer border outside the scrolling container so a
                            // list that fits never scrolls by a 2 px border sliver.
                            let inner_max_h =
                                (px(SELECT_CONTENT_MAX_HEIGHT * scale).min(max_height) - px(2.))
                                    .max(px(0.));
                            let surface = div()
                                .id((panel_id, "listbox"))
                                .debug_selector(|| "select-listbox".into())
                                .role(Role::ListBox)
                                .aria_label(panel_label)
                                .track_focus(&list_focus)
                                .occlude()
                                .flex()
                                .flex_col()
                                .when_else(
                                    wrap_rows,
                                    |el| el.w(popup_width.min(max_width)),
                                    |el| el.min_w(popup_width.min(max_width)).max_w(max_width),
                                )
                                .rounded(px(CONTROL_RADIUS + 1.))
                                .bg(theme.overlay)
                                .border_1()
                                .border_color(theme.border)
                                .shadow_md()
                                .on_mouse_down_out(move |event, window, cx| {
                                    if dismiss_trigger_bounds.get().contains(&event.position) {
                                        return;
                                    }
                                    dismiss_entity
                                        .update(cx, |this, cx| this.close(false, window, cx));
                                })
                                .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                                    release_entity.update(cx, |this, _| this.pressed_at = None);
                                })
                                .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
                                    release_out_entity.update(cx, |this, cx| {
                                        let click = this.ends_opening_click(event.position);
                                        if this.pressed_at.take().is_some() && !click {
                                            this.close(true, window, cx);
                                        }
                                    });
                                })
                                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                    match event.keystroke.key.as_str() {
                                        "down" => {
                                            cx.stop_propagation();
                                            list_key_entity.update(cx, |this, cx| this.step(1, cx));
                                        }
                                        "up" => {
                                            cx.stop_propagation();
                                            list_key_entity
                                                .update(cx, |this, cx| this.step(-1, cx));
                                        }
                                        "home" => {
                                            cx.stop_propagation();
                                            list_key_entity.update(cx, |this, cx| {
                                                if let Some(first) = this.first_enabled() {
                                                    this.highlighted = Some(first);
                                                    this.scroll.scroll_to_item(first);
                                                    cx.notify();
                                                }
                                            });
                                        }
                                        "end" => {
                                            cx.stop_propagation();
                                            list_key_entity.update(cx, |this, cx| {
                                                if let Some(last) = this.last_enabled() {
                                                    this.highlighted = Some(last);
                                                    this.scroll.scroll_to_item(last);
                                                    cx.notify();
                                                }
                                            });
                                        }
                                        "enter" | "space" => {
                                            cx.stop_propagation();
                                            list_key_entity.update(cx, |this, cx| {
                                                if let Some(ix) = this.highlighted {
                                                    this.choose_index(ix, window, cx);
                                                }
                                            });
                                        }
                                        "escape" | "tab" => {
                                            cx.stop_propagation();
                                            list_key_entity.update(cx, |this, cx| {
                                                this.close(true, window, cx)
                                            });
                                        }
                                        _ => {}
                                    }
                                })
                                .child(list.max_h(inner_max_h));
                            let mut surface =
                                super::motion::menu_in(surface, "select-in").into_any_element();
                            let measured = surface.layout_as_root(
                                size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                                window,
                                cx,
                            );

                            let mut x = if borderless {
                                trigger_bounds.right() - measured.width
                            } else {
                                trigger_bounds.left()
                            };
                            let mut y = trigger_bounds.bottom() + px(SPACE_LG * scale);
                            let right = viewport.width - frame.right;
                            let bottom = viewport.height - frame.bottom;
                            if x < frame.left || x + measured.width > right {
                                x = x.clamp(
                                    frame.left + margin,
                                    (right - margin - measured.width).max(frame.left + margin),
                                );
                            }
                            if y < frame.top || y + measured.height > bottom {
                                y = y.clamp(
                                    frame.top + margin,
                                    (bottom - margin - measured.height).max(frame.top + margin),
                                );
                            }
                            surface.prepaint_at(point(x, y), window, cx);
                            surface
                        },
                        |_, mut list, window, cx| list.paint(window, cx),
                    )
                    .absolute(),
                )
                .with_priority(POPOVER_PRIORITY),
            );
        }

        wrapper
    }
}

fn render_icon(icon: &SelectIcon, theme: Theme, scale: f32) -> AnyElement {
    match icon {
        SelectIcon::Icon(path) => svg()
            .path(*path)
            .size(px(CONTROL_ICON_SM * scale))
            .flex_none()
            .text_color(theme.dimmed)
            .into_any_element(),
        SelectIcon::LocaleFlag(code) => render_locale_flag(code, theme, scale),
    }
}

/// Renders a crisp circular flag badge for Stable's 9 supported locales
/// (`en`, `ru`, `fr`, `de`, `es`, `it`, `pt`, `pt-BR`, `nl`) using pure GPUI
/// vector paths clipped mathematically to a circle (GPUI's `overflow_hidden()`
/// clips only to a rectangle, so every stripe and cross is clipped to the disc
/// before painting, leaving zero coloured square corners at any DPI).
fn render_locale_flag(code: &'static str, theme: Theme, scale: f32) -> AnyElement {
    div()
        .relative()
        .size(px(CONTROL_ICON_SM * scale))
        .flex_none()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_circular_flag(code, bounds, window),
            )
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .border_1()
                .border_color(theme.border),
        )
        .into_any_element()
}

const DISC_SIDES: usize = 32;

/// Clips a convex polygon (in normalized `[0..1] x [0..1]` flag space) against
/// the inscribed regular `DISC_SIDES`-gon of radius `0.5` centred at `(0.5, 0.5)`.
fn clip_to_disc(poly: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut pts = poly.to_vec();
    let r = 0.5_f32;
    let step = std::f32::consts::TAU / DISC_SIDES as f32;
    for k in 0..DISC_SIDES {
        let angle = (k as f32 + 0.5) * step;
        let nx = angle.cos();
        let ny = angle.sin();
        // Half-plane: (x - 0.5) * nx + (y - 0.5) * ny <= r * cos(step / 2)
        let limit = r * (step * 0.5).cos();
        let mut next = Vec::with_capacity(pts.len() + 1);
        if pts.is_empty() {
            return next;
        }
        let mut prev = *pts.last().unwrap();
        let mut prev_d = (prev.0 - 0.5) * nx + (prev.1 - 0.5) * ny - limit;
        for &curr in &pts {
            let curr_d = (curr.0 - 0.5) * nx + (curr.1 - 0.5) * ny - limit;
            if curr_d <= 0.0 {
                if prev_d > 0.0 {
                    let t = prev_d / (prev_d - curr_d);
                    next.push((
                        prev.0 + t * (curr.0 - prev.0),
                        prev.1 + t * (curr.1 - prev.1),
                    ));
                }
                next.push(curr);
            } else if prev_d <= 0.0 {
                let t = prev_d / (prev_d - curr_d);
                next.push((
                    prev.0 + t * (curr.0 - prev.0),
                    prev.1 + t * (curr.1 - prev.1),
                ));
            }
            prev = curr;
            prev_d = curr_d;
        }
        pts = next;
    }
    pts
}

fn disc_polygon(cx: f32, cy: f32, radius: f32) -> Vec<(f32, f32)> {
    (0..DISC_SIDES)
        .map(|k| {
            let a = (k as f32) * std::f32::consts::TAU / DISC_SIDES as f32;
            (cx + radius * a.cos(), cy + radius * a.sin())
        })
        .collect()
}

fn paint_poly_clipped(
    poly: &[(f32, f32)],
    color: u32,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let clipped = clip_to_disc(poly);
    if clipped.len() < 3 {
        return;
    }
    // Inset slightly by 0.5 px so the fill stays strictly inside the 1 px circular border.
    let ox = f32::from(bounds.origin.x) + 0.5;
    let oy = f32::from(bounds.origin.y) + 0.5;
    let w = (f32::from(bounds.size.width) - 1.0).max(1.0);
    let h = (f32::from(bounds.size.height) - 1.0).max(1.0);
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(ox + clipped[0].0 * w), px(oy + clipped[0].1 * h)));
    for &(x, y) in &clipped[1..] {
        pb.line_to(point(px(ox + x * w), px(oy + y * h)));
    }
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, rgb(color));
    }
}

fn paint_rect_clipped(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: u32,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    paint_poly_clipped(
        &[(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
        color,
        bounds,
        window,
    );
}

fn paint_h_stripes(bands: &[(u32, f32)], bounds: Bounds<Pixels>, window: &mut Window) {
    let total: f32 = bands.iter().map(|(_, w)| *w).sum();
    let mut y = 0.0_f32;
    for &(hex, weight) in bands {
        let next_y = y + weight / total;
        paint_rect_clipped(0.0, y, 1.0, next_y, hex, bounds, window);
        y = next_y;
    }
}

fn paint_v_stripes(bands: &[(u32, f32)], bounds: Bounds<Pixels>, window: &mut Window) {
    let total: f32 = bands.iter().map(|(_, w)| *w).sum();
    let mut x = 0.0_f32;
    for &(hex, weight) in bands {
        let next_x = x + weight / total;
        paint_rect_clipped(x, 0.0, next_x, 1.0, hex, bounds, window);
        x = next_x;
    }
}

fn paint_circular_flag(code: &'static str, bounds: Bounds<Pixels>, window: &mut Window) {
    match code {
        "ru" => paint_h_stripes(
            &[(0xffffff, 1.), (0x0052b4, 1.), (0xd80027, 1.)],
            bounds,
            window,
        ),
        "de" => paint_h_stripes(
            &[(0x1a1a1a, 1.), (0xd80027, 1.), (0xffda44, 1.)],
            bounds,
            window,
        ),
        "nl" => paint_h_stripes(
            &[(0xa2001d, 1.), (0xffffff, 1.), (0x0052b4, 1.)],
            bounds,
            window,
        ),
        "es" => paint_h_stripes(
            &[(0xd80027, 1.), (0xffda44, 2.), (0xd80027, 1.)],
            bounds,
            window,
        ),
        "fr" => paint_v_stripes(
            &[(0x0052b4, 1.), (0xffffff, 1.), (0xd80027, 1.)],
            bounds,
            window,
        ),
        "it" => paint_v_stripes(
            &[(0x6da544, 1.), (0xffffff, 1.), (0xd80027, 1.)],
            bounds,
            window,
        ),
        "pt" => {
            paint_rect_clipped(0.0, 0.0, 0.42, 1.0, 0x6da544, bounds, window);
            paint_rect_clipped(0.42, 0.0, 1.0, 1.0, 0xd80027, bounds, window);
            paint_poly_clipped(&disc_polygon(0.42, 0.5, 0.16), 0xffda44, bounds, window);
        }
        "pt-BR" => {
            paint_poly_clipped(&disc_polygon(0.5, 0.5, 0.5), 0x6da544, bounds, window);
            paint_poly_clipped(
                &[(0.5, 0.18), (0.9, 0.5), (0.5, 0.82), (0.1, 0.5)],
                0xffda44,
                bounds,
                window,
            );
            paint_poly_clipped(&disc_polygon(0.5, 0.5, 0.2), 0x0052b4, bounds, window);
        }
        // Default / "en": Union Jack (circle-flags:gb).
        _ => {
            paint_poly_clipped(&disc_polygon(0.5, 0.5, 0.5), 0x0052b4, bounds, window);
            for (t, color) in [(0.16_f32, 0xffffff), (0.08_f32, 0xd80027)] {
                paint_poly_clipped(
                    &[(0.0, t), (t, 0.0), (1.0, 1.0 - t), (1.0 - t, 1.0)],
                    color,
                    bounds,
                    window,
                );
                paint_poly_clipped(
                    &[(1.0 - t, 0.0), (1.0, t), (t, 1.0), (0.0, 1.0 - t)],
                    color,
                    bounds,
                    window,
                );
            }
            paint_rect_clipped(0.0, 0.33, 1.0, 0.67, 0xffffff, bounds, window);
            paint_rect_clipped(0.33, 0.0, 0.67, 1.0, 0xffffff, bounds, window);
            paint_rect_clipped(0.0, 0.40, 1.0, 0.60, 0xd80027, bounds, window);
            paint_rect_clipped(0.40, 0.0, 0.60, 1.0, 0xd80027, bounds, window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, Render, TestAppContext, VisualTestContext};
    use std::cell::RefCell;

    struct SelectHarness {
        select: Entity<Select<&'static str>>,
        picked: Rc<RefCell<Vec<&'static str>>>,
        disabled: bool,
    }

    impl Render for SelectHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().p(px(16.)).w(px(300.)).child(
                select(&self.select, "lang-select", "Language", cx)
                    .placeholder("Choose language")
                    .disabled(self.disabled),
            )
        }
    }

    #[gpui::test]
    fn disabled_select_is_skipped_by_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(360.), px(320.)), |_, cx| SelectHarness {
            select: Select::new(vec![SelectOption::new("en", "English")], Some("en"), cx),
            picked: Rc::default(),
            disabled: true,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            assert!(window.focused(cx).is_none());
        });
    }

    #[gpui::test]
    fn select_opens_navigates_with_arrows_and_emits_change(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let picked = Rc::new(RefCell::new(Vec::new()));
        let picked_sub = picked.clone();
        let select_entity = cx.update(|cx| {
            let s = Select::new(
                vec![
                    SelectOption::new("en", "English").icon(SelectIcon::LocaleFlag("en")),
                    SelectOption::new("de", "Deutsch").icon(SelectIcon::LocaleFlag("de")),
                    SelectOption::new("ru", "Русский").icon(SelectIcon::LocaleFlag("ru")),
                ],
                Some("en"),
                cx,
            );
            cx.subscribe(&s, move |_, SelectChanged(val), _| {
                picked_sub.borrow_mut().push(*val);
            })
            .detach();
            s
        });
        let select_for_view = select_entity.clone();
        let handle = cx.open_window(size(px(360.), px(320.)), move |_, _| SelectHarness {
            select: select_for_view,
            picked,
            disabled: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.simulate_accessibility_activation();
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Focus trigger via tab stop, Enter opens dropdown, Down moves to "de", Enter selects and closes.
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(select_entity.read_with(&cx, |s, _| s.is_open()));

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        // R12.5: stepping highlights the pending option as active_descendant
        // before Enter commits it, while committed selection stays on "en".
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                *select_entity.read(cx).selected().unwrap(),
                "en",
                "Down alone must not commit selection before Enter"
            );
            // The highlight is what a screen reader follows; "en" stays selected.
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let active = tree["active_descendant_focus"].as_str().unwrap();
            let active = &tree["nodes"][active]["aria"];
            assert_eq!(active["role"], "ListBoxOption", "{tree}");
            assert_eq!(active["label"], "Deutsch");
            assert_eq!(active["selected"], false);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(
            select_entity.read_with(&cx, |s, _| *s.selected().unwrap()),
            "de"
        );
        // The closed control says what is chosen.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes
                    .values()
                    .any(|node| node["aria"]["role"] == "ComboBox"
                        && node["aria"]["value"] == "Deutsch"),
                "{nodes:#?}"
            );
        });
        let seen: Vec<&'static str> = handle
            .entity(&cx)
            .unwrap()
            .read_with(&cx, |h, _| h.picked.borrow().clone());
        assert_eq!(seen, vec!["de"]);

        // Opening again and pressing Escape closes without changing selection.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert!(select_entity.read_with(&cx, |s, _| s.is_open()));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(
            select_entity.read_with(&cx, |s, _| *s.selected().unwrap()),
            "de"
        );

        // Clicking the trigger opens and clicking it again closes once (no double toggle).
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let trigger_center = select_entity.read_with(&cx, |s, _| s.trigger_bounds.get().center());
        cx.simulate_mouse_down(trigger_center, MouseButton::Left, Modifiers::default());
        assert!(
            select_entity.read_with(&cx, |s, _| s.is_open()),
            "the press opens"
        );
        cx.simulate_mouse_up(trigger_center, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(select_entity.read_with(&cx, |s, _| s.is_open()));

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(trigger_center, Modifiers::default());
        cx.run_until_parked();
        assert!(
            !select_entity.read_with(&cx, |s, _| s.is_open()),
            "clicking the trigger while open must close without reopening"
        );

        // One press opens, drags to an option and picks it on the release.
        let press = |cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(trigger_center, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        press(&mut cx);
        let list = cx.debug_bounds("select-listbox").unwrap();
        let first = point(list.center().x, list.top() + px(20.));
        cx.simulate_mouse_move(first, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(
            select_entity.read_with(&cx, |s, _| *s.selected().unwrap()),
            "en"
        );
        let picks = |cx: &VisualTestContext| {
            handle
                .entity(cx)
                .unwrap()
                .read_with(cx, |h, _| h.picked.borrow().clone())
        };
        assert_eq!(picks(&cx), vec!["de", "en"], "picked once");

        // Let go outside the list, the same press picks nothing and closes it.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        press(&mut cx);
        let outside = point(list.center().x, list.bottom() + px(30.));
        cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(picks(&cx).len(), 2);

        // A plain click on an option still picks it once.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(trigger_center, Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(first, Modifiers::default());
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(picks(&cx).len(), 3);
    }

    #[gpui::test]
    fn select_trigger_scales_with_interface_size(cx: &mut TestAppContext) {
        use crate::shell::settings::PreferenceEdit;

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let select_entity = cx.update(|cx| {
            Select::new(
                vec![
                    SelectOption::new("en", "English").icon(SelectIcon::LocaleFlag("en")),
                    SelectOption::new("de", "Deutsch").icon(SelectIcon::LocaleFlag("de")),
                ],
                Some("en"),
                cx,
            )
        });
        let select_for_view = select_entity.clone();
        let handle = cx.open_window(size(px(360.), px(320.)), move |_, _| SelectHarness {
            select: select_for_view,
            picked: Rc::new(RefCell::new(Vec::new())),
            disabled: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);

        let measure = |scale_ix: usize, cx: &mut VisualTestContext| -> f32 {
            cx.update(|window, cx| {
                Settings::set_preference(PreferenceEdit::UiScale(scale_ix), cx);
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let bounds = select_entity.read_with(cx, |s, _| s.trigger_bounds.get());
            f32::from(bounds.size.height)
        };

        let compact = measure(1, &mut cx); // 0.9x
        let default = measure(2, &mut cx); // 1.0x
        let large = measure(4, &mut cx); // 1.25x

        assert!(
            compact < default - 1.0 && default < large - 3.0,
            "Select trigger height must scale with Interface Size: compact={compact:.1}, default={default:.1}, large={large:.1}"
        );
        assert!(
            (large - CONTROL_HEIGHT_SM * 1.25).abs() <= 2.0,
            "Large Select trigger height should be ~{:.1} px, got {large:.1}",
            CONTROL_HEIGHT_SM * 1.25
        );
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::UiScale(2), cx);
        });
    }

    #[gpui::test]
    fn select_popup_stays_inside_the_client_frame(cx: &mut TestAppContext) {
        use crate::shell::settings::PreferenceEdit;

        struct EdgeSelect {
            select: Entity<Select<&'static str>>,
            left: Pixels,
        }

        impl Render for EdgeSelect {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().pl(self.left).child(div().w(px(230.)).child(select(
                    &self.select,
                    "page-output",
                    "Output",
                    cx,
                )))
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let entity = cx.update(|cx| {
            Select::new(
                vec![
                    SelectOption::new("inherit", "Dokumenteinstellung übernehmen · Farbe"),
                    SelectOption::new("color", "Farbe"),
                ],
                Some("inherit"),
                cx,
            )
        });
        let width = px(600.);
        let inset = px(20.);
        let view = entity.clone();
        let window = cx.open_window(size(width, px(320.)), move |_, _| EdgeSelect {
            select: view,
            left: px(0.),
        });
        cx.simulate_window_decorations_change(
            window.into(),
            gpui::Decorations::Client {
                tiling: gpui::Tiling::default(),
            },
        );
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        for scale in [2, 4] {
            window
                .update(&mut cx, |view, window, cx| {
                    view.left = px(40.);
                    window.set_client_inset(inset);
                    Settings::set_preference(PreferenceEdit::UiScale(scale), cx);
                    cx.notify();
                })
                .unwrap();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let trigger = entity.read_with(&cx, |s, _| s.trigger_bounds.get());
            cx.simulate_click(trigger.center(), Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let fitting = cx.debug_bounds("select-listbox").unwrap();
            assert_eq!(fitting.left(), trigger.left());
            assert!(fitting.size.width > trigger.size.width);
            cx.simulate_keystrokes("escape");

            // The desired bounds enter the frame shadow but fit in the raw viewport.
            window
                .update(&mut cx, |view, _, cx| {
                    view.left = width - fitting.size.width - inset / 2.;
                    cx.notify();
                })
                .unwrap();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let trigger = entity.read_with(&cx, |s, _| s.trigger_bounds.get());
            cx.simulate_click(trigger.center(), Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let snapped = cx.debug_bounds("select-listbox").unwrap();
            assert_eq!(snapped.size, fitting.size);
            assert!(
                snapped.right() <= width - inset - px(POPOVER_MARGIN),
                "{snapped:?}"
            );
            cx.simulate_keystrokes("escape");
        }
    }

    #[gpui::test]
    fn selecting_another_option_keeps_the_list_width(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let entity = cx.update(|cx| {
            Select::new(
                vec![
                    SelectOption::new("short", "Short"),
                    SelectOption::new("long", "A label much wider than the trigger of this select"),
                ],
                Some("short"),
                cx,
            )
        });
        let view = entity.clone();
        let handle = cx.open_window(size(px(700.), px(320.)), move |_, _| SelectHarness {
            select: view,
            picked: Rc::default(),
            disabled: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        let mut widths = Vec::new();
        for move_key in ["down", "up"] {
            cx.simulate_keystrokes("enter");
            cx.update(|window, cx| window.draw(cx).clear(cx));
            widths.push(cx.debug_bounds("select-listbox").unwrap().size.width);
            cx.simulate_keystrokes(move_key);
            cx.simulate_keystrokes("enter");
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert!((widths[0] - widths[1]).abs() <= px(0.5), "{widths:?}");
    }

    #[gpui::test]
    fn borderless_select_keeps_bounds_stable_and_selects_option(cx: &mut TestAppContext) {
        struct BorderlessHarness {
            select: Entity<Select<&'static str>>,
        }
        impl Render for BorderlessHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(24.))
                    .child("Mode")
                    .child(select(&self.select, "borderless-mode", "Mode", cx).borderless())
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let select_entity = cx.update(|cx| {
            Select::new(
                vec![
                    SelectOption::new("balanced", "Balanced"),
                    SelectOption::new("accurate", "High accuracy"),
                ],
                Some("balanced"),
                cx,
            )
        });
        let select_for_view = select_entity.clone();
        let handle = cx.open_window(size(px(420.), px(280.)), move |_, _| BorderlessHarness {
            select: select_for_view,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let resting = select_entity.read_with(&cx, |s, _| s.trigger_bounds.get());
        assert!(resting.size.width > px(0.) && resting.size.height > px(0.));

        // Focus + open must not shift the borderless trigger's origin or size.
        cx.update(|window, cx| {
            select_entity.update(cx, |s, cx| s.open(window, cx));
            window.draw(cx).clear(cx);
        });
        let opened = select_entity.read_with(&cx, |s, _| s.trigger_bounds.get());
        assert_eq!(resting, opened, "borderless trigger shifted when opened");

        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(
            select_entity.read_with(&cx, |s, _| *s.selected().unwrap()),
            "accurate"
        );
    }

    #[gpui::test]
    fn select_popup_has_no_sliver_scroll_when_options_fit(cx: &mut TestAppContext) {
        struct FitHarness {
            select: Entity<Select<&'static str>>,
        }
        impl Render for FitHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().p(px(24.)).size_full().child(select(
                    &self.select,
                    "fit-select",
                    "Quality",
                    cx,
                ))
            }
        }
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let select_entity = cx.update(|cx| {
            Select::new(
                vec![
                    SelectOption::new("low", "Low"),
                    SelectOption::new("med", "Medium"),
                    SelectOption::new("high", "High"),
                ],
                Some("med"),
                cx,
            )
        });
        let select_for_view = select_entity.clone();
        let handle = cx.open_window(size(px(500.), px(500.)), move |_, _| FitHarness {
            select: select_for_view,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            select_entity.update(cx, |s, cx| s.open(window, cx));
            window.draw(cx).clear(cx);
        });
        let max_y = select_entity.read_with(&cx, |s, _| s.scroll.max_offset().y);
        assert_eq!(
            max_y,
            px(0.),
            "select popup whose options fit must not scroll by a sliver: {max_y:?}"
        );
    }

    #[gpui::test]
    fn select_exposes_aria_description_and_wraps_long_option_rows(cx: &mut TestAppContext) {
        struct WrapHarness {
            select: Entity<Select<&'static str>>,
            wrap: bool,
        }

        impl Render for WrapHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let mut el = select(&self.select, "binarization", "Black-and-white method", cx)
                    .aria_description("Adjusts to the nearby paper and ink.");
                if self.wrap {
                    el = el.whole_label();
                }
                div().w(px(160.)).child(el)
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let options = || {
            vec![
                SelectOption::new("auto", "Auto"),
                SelectOption::new("sauvola", "Shadows and stains (Sauvola)"),
                SelectOption::new("wolf", "Faded text on uneven paper (Wolf)"),
            ]
        };

        let measure = |wrap: bool, cx: &mut TestAppContext| {
            let entity = cx.update(|cx| Select::new(options(), Some("sauvola"), cx));
            let view = entity.clone();
            let window = cx.open_window(size(px(190.), px(320.)), move |_, _| WrapHarness {
                select: view,
                wrap,
            });
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            cx.simulate_accessibility_activation();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|window, cx| {
                entity.update(cx, |s, cx| s.open(window, cx));
                window.draw(cx).clear(cx);
                let nodes = crate::ui::a11y_nodes(window);
                let combo = nodes
                    .values()
                    .find(|n| {
                        n["aria"]["role"] == "ComboBox"
                            && n["aria"]["label"] == "Black-and-white method"
                    })
                    .expect("combobox accessibility node");
                assert_eq!(
                    combo["aria"]["description"].as_str(),
                    Some("Adjusts to the nearby paper and ink.")
                );
            });
            let list_bounds = cx
                .debug_bounds("select-listbox")
                .expect("open select-listbox bounds");
            let trigger_bounds = entity.read_with(&cx, |s, _| s.trigger_bounds());
            (trigger_bounds.size.height, list_bounds.size.height)
        };

        let (trunc_trigger_h, trunc_list_h) = measure(false, cx);
        let (wrap_trigger_h, wrap_list_h) = measure(true, cx);
        assert!(
            wrap_trigger_h > trunc_trigger_h + px(4.),
            "wrapped trigger must grow vertically instead of truncating: wrap={wrap_trigger_h:?} trunc={trunc_trigger_h:?}"
        );
        assert!(
            wrap_list_h > trunc_list_h + px(8.),
            "wrapped dropdown rows must grow vertically instead of truncating: wrap={wrap_list_h:?} trunc={trunc_list_h:?}"
        );
    }

    #[test]
    fn clip_to_disc_keeps_all_flag_geometry_inside_circle() {
        let clipped = clip_to_disc(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        assert!(clipped.len() >= 16);
        for (x, y) in clipped {
            let dist = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
            assert!(
                dist <= 0.501,
                "vertex ({x}, {y}) extends outside the unit flag circle (dist={dist})"
            );
        }
    }
}
