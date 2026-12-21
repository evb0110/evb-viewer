#![allow(dead_code)] // Track D wires ui::Select into settings_page.rs.
//! Dropdown select: Stable's `AppSelect` with optional leading icons (Phosphor
//! icons or circular locale flags matching Stable's `circle-flags` set).
//!
//! Feature code keeps an `Entity<Select<T>>`, renders it with [`select`] and
//! subscribes to [`SelectChanged<T>`]. Pure GPUI + `ui::tokens` (no
//! `gpui_component::select` or `Input`, keeping `gdiplus.dll` out of the
//! Windows executable).
use super::tokens::{
    self, CONTROL_HEIGHT_SM, CONTROL_ICON_SM, CONTROL_RADIUS, FONT_SIZE_SM, FONT_SIZE_XS,
    OPACITY_DISABLED, SPACE_3XL, SPACE_6XL, SPACE_LG, SPACE_SM,
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, PathBuilder, Pixels, RenderOnce, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, anchored, canvas, deferred, div, fill, point,
    prelude::FluentBuilder, px, rgb, rgba, size, svg,
};
use std::{cell::Cell, rc::Rc};

const POPOVER_PRIORITY: usize = 100;
const POPOVER_MARGIN: f32 = 8.;
const POPOVER_MAX_HEIGHT: f32 = 280.;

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
    pub description: Option<SharedString>,
    pub icon: Option<SelectIcon>,
    pub disabled: bool,
}

impl<T> SelectOption<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            description: None,
            icon: None,
            disabled: false,
        }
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
        })
    }

    pub fn selected(&self) -> Option<&T> {
        self.selected.as_ref()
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
        placeholder: None,
        disabled: false,
    }
}

/// Builder element returned by [`select`].
#[derive(IntoElement)]
pub struct SelectElement<T: Clone + PartialEq + 'static> {
    entity: Entity<Select<T>>,
    id: ElementId,
    label: SharedString,
    placeholder: Option<SharedString>,
    disabled: bool,
}

impl<T: Clone + PartialEq + 'static> SelectElement<T> {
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
        let dark = cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark);
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let elevated: gpui::Hsla = rgba(palette.bg_elevated).into();

        let read = self.entity.read(cx);
        let is_open = read.open && !self.disabled;
        let trigger_focus = read.trigger_focus.clone();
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

        let mut trigger = div()
            .id(self.id.clone())
            .role(Role::ComboBox)
            .aria_label(self.label.clone())
            .aria_expanded(is_open)
            .track_focus(&trigger_focus)
            .relative()
            .flex()
            .items_center()
            .w_full()
            .min_h(px(CONTROL_HEIGHT_SM))
            .px(px(SPACE_6XL))
            .py(px(SPACE_SM))
            .gap(px(SPACE_3XL))
            .rounded(px(CONTROL_RADIUS))
            .bg(theme.chrome)
            .border_1()
            .border_color(if focused || is_open {
                theme.primary
            } else {
                theme.strong_border
            })
            .when(disabled, |el| el.opacity(OPACITY_DISABLED))
            .when(!disabled, |el| {
                el.cursor_pointer().hover(move |s| s.bg(elevated))
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if disabled {
                    return;
                }
                cx.stop_propagation();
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
            trigger = trigger.child(render_icon(icon, theme));
        }

        trigger = trigger
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(FONT_SIZE_SM))
                    .text_color(if is_placeholder {
                        theme.dimmed
                    } else {
                        theme.strong
                    })
                    .child(display_text),
            )
            .child(
                svg()
                    .path("ph:caret-down")
                    .size(px(CONTROL_ICON_SM))
                    .flex_none()
                    .text_color(theme.dimmed),
            )
            .child(
                canvas(
                    move |bounds, _, _| probe_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        let mut wrapper = div().relative().w_full().child(trigger);

        if is_open {
            let popup_width = trigger_bounds.size.width.max(px(160.));
            let dismiss_entity = self.entity.clone();
            let list_key_entity = self.entity.clone();

            let mut list = div()
                .id((self.id.clone(), "listbox"))
                .role(Role::ListBox)
                .aria_label(self.label)
                .track_focus(&list_focus)
                .occlude()
                .flex()
                .flex_col()
                .min_w(popup_width)
                .max_h(px(POPOVER_MAX_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .p(px(SPACE_SM))
                .gap(px(2.))
                .rounded(px(CONTROL_RADIUS + 1.))
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.strong_border)
                .shadow_md()
                .on_mouse_down_out(move |_, window, cx| {
                    dismiss_entity.update(cx, |this, cx| this.close(false, window, cx));
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "down" => {
                            cx.stop_propagation();
                            list_key_entity.update(cx, |this, cx| this.step(1, cx));
                        }
                        "up" => {
                            cx.stop_propagation();
                            list_key_entity.update(cx, |this, cx| this.step(-1, cx));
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
                            list_key_entity.update(cx, |this, cx| this.close(true, window, cx));
                        }
                        _ => {}
                    }
                });

            for (ix, opt) in options.iter().enumerate() {
                let is_selected = selected_val.as_ref() == Some(&opt.value);
                let is_highlighted = highlighted == Some(ix);
                let opt_disabled = opt.disabled;
                let choose_entity = self.entity.clone();
                let hover_entity = self.entity.clone();

                let mut row = div()
                    .id((self.id.clone(), SharedString::from(ix.to_string())))
                    .role(Role::ListBoxOption)
                    .aria_label(opt.label.clone())
                    .aria_selected(is_selected)
                    .flex()
                    .items_center()
                    .gap(px(SPACE_3XL))
                    .min_h(px(CONTROL_HEIGHT_SM))
                    .px(px(SPACE_3XL))
                    .py(px(SPACE_SM))
                    .rounded(px(CONTROL_RADIUS - 1.))
                    .when(is_highlighted && !opt_disabled, |el| el.bg(theme.hover))
                    .when(opt_disabled, |el| el.opacity(OPACITY_DISABLED))
                    .when(!opt_disabled, |el| {
                        let hover_bg = theme.hover;
                        el.cursor_pointer().hover(move |s| s.bg(hover_bg))
                    })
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
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if opt_disabled {
                            return;
                        }
                        cx.stop_propagation();
                        choose_entity.update(cx, |this, cx| this.choose_index(ix, window, cx));
                    });

                if let Some(icon) = &opt.icon {
                    row = row.child(render_icon(icon, theme));
                }

                let mut text_col = div().flex().flex_col().flex_1().min_w_0().child(
                    div()
                        .truncate()
                        .text_size(px(FONT_SIZE_SM))
                        .font_weight(if is_selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if opt_disabled {
                            theme.muted
                        } else {
                            theme.text
                        })
                        .child(opt.label.clone()),
                );

                if let Some(desc) = &opt.description {
                    text_col = text_col.child(
                        div()
                            .truncate()
                            .text_size(px(FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(desc.clone()),
                    );
                }

                row = row.child(text_col);

                if is_selected {
                    row = row.child(
                        svg()
                            .path("ph:check")
                            .size(px(CONTROL_ICON_SM))
                            .flex_none()
                            .text_color(theme.primary),
                    );
                }

                list = list.child(row);
            }

            let anchor_pos = point(
                trigger_bounds.origin.x,
                trigger_bounds.bottom() + px(SPACE_LG),
            );
            wrapper = wrapper.child(
                deferred(
                    anchored()
                        .position(anchor_pos)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(POPOVER_MARGIN))
                        .child(list),
                )
                .with_priority(POPOVER_PRIORITY),
            );
        }

        wrapper
    }
}

fn render_icon(icon: &SelectIcon, theme: Theme) -> AnyElement {
    match icon {
        SelectIcon::Icon(path) => svg()
            .path(*path)
            .size(px(CONTROL_ICON_SM))
            .flex_none()
            .text_color(theme.dimmed)
            .into_any_element(),
        SelectIcon::LocaleFlag(code) => render_locale_flag(code, theme),
    }
}

/// Renders a crisp 16x16 circular flag badge for Stable's 9 supported locales
/// (`en`, `ru`, `fr`, `de`, `es`, `it`, `pt`, `pt-BR`, `nl`) using pure GPUI
/// vector/div geometry (no embedded multi-color image assets).
fn render_locale_flag(code: &'static str, theme: Theme) -> AnyElement {
    let inner: AnyElement = match code {
        "ru" => h_stripes(&[(0xffffff, 1.), (0x0052b4, 1.), (0xd80027, 1.)]),
        "de" => h_stripes(&[(0x1a1a1a, 1.), (0xd80027, 1.), (0xffda44, 1.)]),
        "nl" => h_stripes(&[(0xa2001d, 1.), (0xffffff, 1.), (0x0052b4, 1.)]),
        "es" => h_stripes(&[(0xd80027, 1.), (0xffda44, 2.), (0xd80027, 1.)]),
        "fr" => v_stripes(&[(0x0052b4, 1.), (0xffffff, 1.), (0xd80027, 1.)]),
        "it" => v_stripes(&[(0x6da544, 1.), (0xffffff, 1.), (0xd80027, 1.)]),
        "pt" => div()
            .relative()
            .size_full()
            .flex()
            .child(div().h_full().w(px(6.5)).bg(rgb(0x6da544)))
            .child(div().h_full().flex_1().bg(rgb(0xd80027)))
            .child(
                div()
                    .absolute()
                    .left(px(4.))
                    .top(px(5.5))
                    .size(px(5.))
                    .rounded_full()
                    .bg(rgb(0xffda44)),
            )
            .into_any_element(),
        "pt-BR" => canvas(
            |_, _, _| {},
            |bounds, _, window, _| {
                window.paint_quad(fill(bounds, rgb(0x6da544)));
                let cx = bounds.center().x;
                let cy = bounds.center().y;
                let rx = bounds.size.width * 0.4;
                let ry = bounds.size.height * 0.32;
                let mut diamond = PathBuilder::fill();
                diamond.move_to(point(cx, cy - ry));
                diamond.line_to(point(cx + rx, cy));
                diamond.line_to(point(cx, cy + ry));
                diamond.line_to(point(cx - rx, cy));
                diamond.close();
                if let Ok(path) = diamond.build() {
                    window.paint_path(path, rgb(0xffda44));
                }
                let r = bounds.size.width * 0.2;
                let circle = Bounds::from_corners(point(cx - r, cy - r), point(cx + r, cy + r));
                let mut quad = fill(circle, rgb(0x0052b4));
                quad.corner_radii = gpui::Corners::all(r);
                window.paint_quad(quad);
            },
        )
        .size_full()
        .into_any_element(),
        // Default / "en": Union Jack (circle-flags:gb).
        _ => canvas(
            |_, _, _| {},
            |bounds, _, window, _| {
                window.paint_quad(fill(bounds, rgb(0x0052b4)));
                let w = bounds.size.width;
                let h = bounds.size.height;
                let ox = bounds.origin.x;
                let oy = bounds.origin.y;
                let mut paint_diag = |thickness: f32, color: u32| {
                    let t = w * thickness;
                    let mut a = PathBuilder::fill();
                    a.move_to(point(ox, oy + t));
                    a.line_to(point(ox + t, oy));
                    a.line_to(point(ox + w, oy + h - t));
                    a.line_to(point(ox + w - t, oy + h));
                    a.close();
                    if let Ok(p) = a.build() {
                        window.paint_path(p, rgb(color));
                    }
                    let mut b = PathBuilder::fill();
                    b.move_to(point(ox + w - t, oy));
                    b.line_to(point(ox + w, oy + t));
                    b.line_to(point(ox + t, oy + h));
                    b.line_to(point(ox, oy + h - t));
                    b.close();
                    if let Ok(p) = b.build() {
                        window.paint_path(p, rgb(color));
                    }
                };
                paint_diag(0.16, 0xffffff);
                paint_diag(0.08, 0xd80027);
                let cx = bounds.center().x;
                let cy = bounds.center().y;
                // White cross
                window.paint_quad(fill(
                    Bounds::new(point(ox, cy - h * 0.17), size(w, h * 0.34)),
                    rgb(0xffffff),
                ));
                window.paint_quad(fill(
                    Bounds::new(point(cx - w * 0.17, oy), size(w * 0.34, h)),
                    rgb(0xffffff),
                ));
                // Red cross
                window.paint_quad(fill(
                    Bounds::new(point(ox, cy - h * 0.1), size(w, h * 0.2)),
                    rgb(0xd80027),
                ));
                window.paint_quad(fill(
                    Bounds::new(point(cx - w * 0.1, oy), size(w * 0.2, h)),
                    rgb(0xd80027),
                ));
            },
        )
        .size_full()
        .into_any_element(),
    };

    div()
        .size(px(CONTROL_ICON_SM))
        .flex_none()
        .rounded_full()
        .overflow_hidden()
        .border_1()
        .border_color(theme.border)
        .child(inner)
        .into_any_element()
}

fn h_stripes(bands: &[(u32, f32)]) -> AnyElement {
    let total: f32 = bands.iter().map(|(_, w)| *w).sum();
    let mut col = div().size_full().flex().flex_col();
    for (hex, weight) in bands {
        col = col.child(
            div()
                .w_full()
                .h(gpui::relative(*weight / total))
                .bg(rgb(*hex)),
        );
    }
    col.into_any_element()
}

fn v_stripes(bands: &[(u32, f32)]) -> AnyElement {
    let total: f32 = bands.iter().map(|(_, w)| *w).sum();
    let mut row = div().size_full().flex();
    for (hex, weight) in bands {
        row = row.child(
            div()
                .h_full()
                .w(gpui::relative(*weight / total))
                .bg(rgb(*hex)),
        );
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, TestAppContext, VisualTestContext};
    use std::cell::RefCell;

    struct SelectHarness {
        select: Entity<Select<&'static str>>,
        picked: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for SelectHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().p(px(16.)).w(px(300.)).child(
                select(&self.select, "lang-select", "Language", cx).placeholder("Choose language"),
            )
        }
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
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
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
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(!select_entity.read_with(&cx, |s, _| s.is_open()));
        assert_eq!(
            select_entity.read_with(&cx, |s, _| *s.selected().unwrap()),
            "de"
        );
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
    }
}
