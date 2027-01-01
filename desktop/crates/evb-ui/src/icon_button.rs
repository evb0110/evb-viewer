//! Structural icon-only button primitive (`IconButton`).
//!
//! Every icon-only clickable (toolbar buttons, title-row buttons, sidebar
//! tabs, header actions, close/clear buttons, colour swatches) takes a
//! required localized `label` at construction time. That single label drives
//! both the accessible name (`aria_label`) and the tooltip (with optional
//! platform-formatted shortcut and the reason of a refusal). There is no constructor
//! without a label.

use crate::{
    ControlStates as _, Held, KeyboardControl as _, Look, Press, StateColors, TOOLTIP_DELAY,
    TooltipExt as _, WindowOverlays, motion,
    press::{navigation_cursor, refuse},
    tokens,
    tooltip::tooltip_body,
};
use gpui::{
    Anchor, AnyElement, App, ClickEvent, ElementId, FocusHandle, Hsla, IntoElement, KeyDownEvent,
    MouseButton, Pixels, Role, SharedString, Window, WindowControlArea, div, prelude::*, px, svg,
};

/// The hover group of a caption button and its icon.
const CAPTION: &str = "caption-button";

enum Content {
    Icon(&'static str),
    Custom(AnyElement),
}

/// An icon-only interactive control whose accessible name and tooltip are
/// structurally guaranteed by its constructor.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    label: SharedString,
    tooltip_label: Option<SharedString>,
    description: Option<SharedString>,
    shortcut: SharedString,
    content: Content,
    role: Role,
    navigates: bool,
    selected: Option<bool>,
    pressed: Option<bool>,
    expanded: Option<bool>,
    window_control_area: Option<WindowControlArea>,
    width: Option<Pixels>,
    height: Option<Pixels>,
    padding_x: Option<Pixels>,
    icon_size: Option<Pixels>,
    radius: Option<Pixels>,
    round_corners: Option<(bool, bool)>,
    icon_color: Option<Hsla>,
    bg_color: Option<Hsla>,
    states: Option<StateColors>,
    open: bool,
    hover_fg: Option<Hsla>,
    border_color: Option<Hsla>,
    focus: Option<FocusHandle>,
    active: bool,
    in_list_row: bool,
    hover_group: Option<SharedString>,
    press: Option<Press>,
}

impl IconButton {
    /// Creates an icon-only button with a Phosphor `icon` (`"ph:..."`) and a
    /// required localized `label` used for both `aria_label` and tooltip.
    pub fn new(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::with_content(id, label, Content::Icon(icon))
    }

    /// Creates an icon-only control with custom visual content (for example a
    /// colour swatch or a badged icon) and a required localized `label`.
    pub fn custom(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        content: impl IntoElement,
    ) -> Self {
        Self::with_content(id, label, Content::Custom(content.into_any_element()))
    }

    /// The dialog around it keeps the focus and has its keyboard cursor here.
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn navigates(mut self) -> Self {
        self.navigates = true;
        self
    }

    fn with_content(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        content: Content,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tooltip_label: None,
            description: None,
            shortcut: SharedString::default(),
            content,
            role: Role::Button,
            navigates: false,
            selected: None,
            pressed: None,
            expanded: None,
            window_control_area: None,
            width: None,
            height: None,
            padding_x: None,
            icon_size: None,
            radius: None,
            round_corners: None,
            icon_color: None,
            bg_color: None,
            states: None,
            open: false,
            hover_fg: None,
            border_color: None,
            focus: None,
            active: false,
            in_list_row: false,
            hover_group: None,
            press: None,
        }
    }

    /// Appends a platform-formatted shortcut to both tooltip and `aria_keyshortcuts`.
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    /// Overrides the visible tooltip text while keeping the constructor `label`
    /// as the accessible name (`aria_label`), for example when `aria_label`
    /// includes row context or a toggle shows a contextual hint.
    pub fn tooltip_text(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip_label = Some(text.into());
        self
    }

    /// Sets `aria_description` on the button.
    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Active styling. A tab or a choice also reports it as selected; a plain button reports
    /// nothing, so one that keeps a state uses `pressed`.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Toggle-button pressed state (`aria_toggled` + active styling).
    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = Some(pressed);
        self.selected = Some(pressed);
        self
    }

    /// Sets `aria_expanded` for a trigger that opens a popover or menu without
    /// changing its resting surface fill.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// Marks this button as a native window caption control (minimise, maximise,
    /// close): occludes the title-bar drag area, stays out of the Tab order, and
    /// leaves clicks to the OS when no press handler is attached.
    pub fn window_control_area(mut self, area: WindowControlArea) -> Self {
        self.window_control_area = Some(area);
        self
    }

    /// Overrides the default `Role::Button` (e.g. `Role::Tab` for icon-only sidebar tabs).
    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.width = Some(size);
        self.height = Some(size);
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    pub fn height(mut self, height: Pixels) -> Self {
        self.height = Some(height);
        self
    }

    pub fn padding_x(mut self, padding_x: Pixels) -> Self {
        self.padding_x = Some(padding_x);
        self
    }

    pub fn icon_size(mut self, size: Pixels) -> Self {
        self.icon_size = Some(size);
        self
    }

    pub fn radius(mut self, radius: Pixels) -> Self {
        self.radius = Some(radius);
        self
    }

    /// Rounds only the left (`(true, false)`) or right (`(false, true)`) corners.
    pub fn round_sides(mut self, left: bool, right: bool) -> Self {
        self.round_corners = Some((left, right));
        self
    }

    pub fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = Some(color);
        self
    }

    pub fn bg(mut self, color: Hsla) -> Self {
        self.bg_color = Some(color);
        self
    }

    pub fn states(mut self, states: StateColors) -> Self {
        self.states = Some(states);
        self
    }

    /// Its menu or popover is open: the look of a pressed button, for as long as that lasts.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn hover_fg(mut self, color: Hsla) -> Self {
        self.hover_fg = Some(color);
        self
    }

    pub fn border_color(mut self, color: Hsla) -> Self {
        self.border_color = Some(color);
        self
    }

    /// Also draws the button as hovered while the pointer is anywhere in the element group `name`.
    pub fn hover_group(mut self, name: impl Into<SharedString>) -> Self {
        self.hover_group = Some(name.into());
        self
    }

    /// Tracks `focus` so keyboard focus shows the tooltip and Escape hides it.
    pub fn focus_handle(mut self, focus: FocusHandle) -> Self {
        self.focus = Some(focus);
        self
    }

    /// For a button inside a focusable list row whose row owns the Tab stop.
    /// Keeps the button out of the Tab order so inactive rows do not add hidden
    /// stops, while keeping its pointer click, accessible name, and tooltip.
    pub fn in_list_row(mut self) -> Self {
        self.in_list_row = true;
        self
    }

    /// What it does for the pointer, the keys and a screen reader, or that it refuses now: then it
    /// is grey and the tooltip says the reason. Without a press it only shows its tooltip.
    pub fn press(mut self, press: Press) -> Self {
        self.press = Some(press);
        self
    }

    pub fn on_click(self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.press(Press::run(handler))
    }

    /// For a button whose row disappears when activated.
    pub fn on_remove(self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.press(Press::once(true, handler))
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let disabled = self.press.as_ref().is_some_and(Press::refused);
        let look = Look::of(cx);
        let theme = look.theme();
        let scale = look.scale(window);
        let selected = self.selected.unwrap_or(false);
        let default_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let height = self.height.unwrap_or_else(|| px(default_h));
        let width = self.width.unwrap_or(height);
        let icon_size = self
            .icon_size
            .unwrap_or_else(|| px(tokens::TOOLBAR_ICON_SIZE * scale));
        let radius = self
            .radius
            .unwrap_or_else(|| px(tokens::TOOLBAR_BUTTON_RADIUS));
        let ink = self.icon_color.unwrap_or(if selected {
            theme.primary
        } else {
            theme.text.opacity(0.86)
        });
        let held = if self.open {
            Held::Open
        } else {
            selected.into()
        };
        let hover_fg = self
            .hover_fg
            .unwrap_or(if selected { theme.primary } else { theme.text });

        let detail = match &self.press {
            Some(Press::Refused(Some(reason))) => reason.clone(),
            _ => SharedString::default(),
        };
        let label = self.label.clone();
        let tip_text = self.tooltip_label.unwrap_or_else(|| label.clone());
        let shortcut = self.shortcut.clone();

        let keyboard_focused = self
            .focus
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window) && window.last_input_was_keyboard());

        let selector = format!("icon-button:{}", self.id);
        let mut button = div()
            .debug_selector(|| selector)
            .id(self.id)
            .role(self.role)
            .when(
                self.active
                    && !self
                        .focus
                        .as_ref()
                        .is_some_and(|own| own.is_focused(window)),
                |el| el.aria_active_descendant(),
            )
            .when_else(self.navigates && !disabled, navigation_cursor, |el| {
                el.cursor_default()
            })
            .aria_label(label.clone())
            .when_some(self.description.clone(), |el, desc| {
                el.aria_description(desc)
            })
            .when_some(self.expanded, |el, open| el.aria_expanded(open))
            .when_some(self.window_control_area, |el, area| {
                el.group(CAPTION).occlude().window_control_area(area)
            })
            .when(!shortcut.is_empty(), |el| {
                el.aria_keyshortcuts(shortcut.clone())
            })
            // A button with a selected state offers Windows accessibility tools no press.
            .when_some(
                self.selected.filter(|_| self.role != Role::Button),
                |el, sel| el.aria_selected(sel),
            )
            // Of a radio button every system asks whether it is checked.
            .when_some(
                self.pressed
                    .or(self.selected.filter(|_| self.role == Role::RadioButton)),
                |el, pressed| {
                    el.aria_toggled(if pressed {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                },
            )
            .when_some(self.focus.as_ref(), |el, handle| {
                let handle = if self.in_list_row {
                    handle.clone().tab_stop(false)
                } else {
                    handle.clone()
                };
                el.track_focus(&handle)
            })
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_w(width)
            .h(height)
            .when_some(self.padding_x, |el, px_val| el.px(px_val))
            .text_color(ink)
            .when_some(self.bg_color, |el, color| el.bg(color))
            .when_some(self.border_color, |el, color| {
                el.border_1().border_color(color)
            })
            .on_hover(|entered, window, cx| {
                if *entered {
                    WindowOverlays::arm_tooltips(window, cx);
                }
            })
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    WindowOverlays::dismiss_tooltips(window, cx);
                }
            })
            .app_tooltip_with(
                tip_text.clone(),
                shortcut.clone(),
                detail.clone(),
                TOOLTIP_DELAY,
            );

        button = match self.round_corners {
            Some((true, false)) => button.rounded_l(radius),
            Some((false, true)) => button.rounded_r(radius),
            Some((false, false)) => button,
            _ => button.rounded(radius),
        };

        let states = self.states.unwrap_or(theme.bar);
        let caption = self.window_control_area.is_some();
        let focusable = !caption && (!self.in_list_row || self.focus.is_some());
        if disabled {
            // A focused button that turns grey keeps the focus; Tab skips it from then on.
            button = refuse(button)
                .when(focusable, |el| el.keyboard_control(theme).tab_stop(false))
                .when(selected, |el| states.mark_on(el))
                .opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY);
        } else {
            button = button
                .when(focusable, |el| {
                    el.keyboard_control(theme)
                        .when(self.in_list_row, |el| el.tab_stop(false))
                })
                .control_states_in_group(states.lifting(hover_fg), held, self.hover_group);
            if caption {
                if let Some(Press::Run(action)) = self.press {
                    button = button
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            action(event, window, cx);
                        });
                }
            } else {
                button = button.on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                });
                if let Some(Press::Run(action)) = self.press {
                    button = button.on_click(move |event, window, cx| action(event, window, cx));
                }
            }
        }

        let visual = match self.content {
            // An icon does not take the ink of its button, and Close turns solid under the pointer.
            Content::Icon(icon) if caption => svg()
                .path(icon)
                .size(icon_size)
                .flex_none()
                .text_color(ink)
                .group_hover(CAPTION, move |style| style.text_color(hover_fg))
                .into_any_element(),
            Content::Icon(icon) => motion::icon(icon, icon_size, ink).into_any_element(),
            Content::Custom(element) => element,
        };
        button = button.child(visual);

        if keyboard_focused
            && !WindowOverlays::menu_open(window, cx)
            && !WindowOverlays::tooltips_dismissed(window, cx)
        {
            let tip_label = tip_text;
            let tip_shortcut = shortcut;
            let tip_detail = detail;
            let theme_c = theme;
            button = button.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(gpui::Edges::all(px(8.)))
                        .child(motion::menu_in(
                            div()
                                .mt(height + px(4.))
                                .px_2p5()
                                .py_1()
                                .rounded(px(tokens::RADIUS_MD))
                                .border_1()
                                .border_color(theme_c.border)
                                .bg(theme_c.overlay)
                                .text_color(theme_c.text)
                                .text_size(look.font_px(tokens::FONT_SIZE_XS))
                                .shadow_md()
                                .child(tooltip_body(tip_label, tip_shortcut, tip_detail, cx)),
                            "focus-tooltip-in",
                        )),
                )
                .with_priority(95),
            );
        }

        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Theme, contrast};
    use gpui::{Context, TestAppContext, VisualTestContext};

    struct ToggleHost;

    impl Render for ToggleHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                IconButton::new("scroll-toggle", "ph:scroll", "Continuous scrolling").pressed(true),
            )
        }
    }

    #[gpui::test]
    fn pressed_toolbar_button_uses_quiet_accent_soft_fill_and_outline_icon(
        cx: &mut TestAppContext,
    ) {
        use gpui::rgba;

        let (_, cx) = cx.add_window_view(|_, _| ToggleHost);
        let mut cx = VisualTestContext::from_window(cx.window_handle(), cx);
        let away = gpui::point(px(400.), px(400.));

        for dark in [false, true] {
            cx.simulate_mouse_move(away, None, gpui::Modifiers::none());
            cx.update(|window, cx| {
                contrast::set(None);
                cx.set_global(Look {
                    dark,
                    ..Look::default()
                });
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let bounds = cx
                .debug_bounds("icon-button:scroll-toggle")
                .expect("scroll-toggle bounds");
            cx.update(|window, _| {
                let palette = contrast::palette(dark);
                let theme = Theme::new(dark);
                assert_eq!(
                    theme.bar.on,
                    rgba(palette.accent_soft_bg).into(),
                    "bar.on must match quiet accent_soft_bg (dark={dark})"
                );
                let scaled = bounds.scale(window.scale_factor());
                let fill: gpui::Background = theme.bar.on.into();
                assert!(
                    window
                        .painted_quads()
                        .iter()
                        .any(|q| q.bounds == scaled && q.background == fill),
                    "active button must paint quiet bar.on fill (dark={dark})"
                );
            });
            cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let scaled = bounds.scale(window.scale_factor());
                let hover_fill: gpui::Background = Theme::new(dark).bar.on_hover.into();
                assert!(
                    window
                        .painted_quads()
                        .iter()
                        .any(|q| q.bounds == scaled && q.background == hover_fill),
                    "hovered active button must paint bar.on_hover fill (dark={dark})"
                );
            });
        }

        // Contrast themes keep their own active fill and inset frame (tested in ui::state).
        cx.simulate_mouse_move(away, None, gpui::Modifiers::none());
        cx.update(|window, cx| {
            contrast::set(Some(contrast::AQUATIC));
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let bounds = cx
            .debug_bounds("icon-button:scroll-toggle")
            .expect("scroll-toggle bounds");
        cx.update(|window, _| {
            let scaled = bounds.scale(window.scale_factor());
            let fill: gpui::Background = Theme::new(true).bar.on.into();
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|q| q.bounds == scaled && q.background == fill),
                "active button must paint contrast theme bar.on fill"
            );
            contrast::set(None);
        });
    }

    #[gpui::test]
    fn in_list_row_keeps_icon_button_out_of_tab_order_while_still_clickable(
        cx: &mut TestAppContext,
    ) {
        use std::{cell::Cell, rc::Rc};

        struct RowHost {
            before: FocusHandle,
            row_btn: FocusHandle,
            after: FocusHandle,
            in_row: bool,
            clicks: Rc<Cell<usize>>,
        }

        impl Render for RowHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicks = self.clicks.clone();
                let action = IconButton::new("row-action", "ph:trash", "Remove")
                    .when(self.in_row, IconButton::in_list_row)
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
                let with_handle = IconButton::new("row-menu", "ph:dots-three", "Actions")
                    .focus_handle(self.row_btn.clone())
                    .when(self.in_row, IconButton::in_list_row);
                div()
                    .size_full()
                    .flex()
                    .child(div().id("before").track_focus(&self.before).size(px(20.)))
                    .child(action)
                    .child(with_handle)
                    .child(div().id("after").track_focus(&self.after).size(px(20.)))
            }
        }

        let clicks = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| RowHost {
            before: cx.focus_handle().tab_stop(true),
            row_btn: cx.focus_handle().tab_stop(true),
            after: cx.focus_handle().tab_stop(true),
            in_row: true,
            clicks: clicks.clone(),
        });
        let mut cx = VisualTestContext::from_window(cx.window_handle(), cx);
        let (before, after) = cx.read(|cx| {
            let h = host.read(cx);
            (h.before.clone(), h.after.clone())
        });

        cx.update(|window, cx| {
            window.focus(&before, cx);
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            assert!(
                after.is_focused(window),
                "Tab must skip IconButtons marked in_list_row()"
            );
            window.focus_prev(cx);
            assert!(
                before.is_focused(window),
                "Shift+Tab must skip IconButtons marked in_list_row()"
            );
        });

        let bounds = cx
            .debug_bounds("icon-button:row-action")
            .expect("row-action bounds");
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        assert_eq!(
            clicks.get(),
            1,
            "in_list_row() button must still handle pointer clicks"
        );

        // Without in_list_row(), Tab stops on the button before reaching `after`.
        cx.update(|window, cx| {
            host.update(cx, |h, cx| {
                h.in_row = false;
                cx.notify();
            });
            window.focus(&before, cx);
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            assert!(
                !after.is_focused(window),
                "ordinary IconButton must remain a Tab stop"
            );
        });
    }

    #[gpui::test]
    fn caption_and_solid_icon_buttons_keep_their_states_and_tab_order(cx: &mut TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        struct CaptionHost {
            before: FocusHandle,
            after: FocusHandle,
            clicks: Rc<Cell<usize>>,
        }

        impl Render for CaptionHost {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let theme = Look::of(cx).theme();
                let swatch_fill: Hsla = gpui::rgba(0x7c3aedff).into();
                let clicks = self.clicks.clone();
                div()
                    .size_full()
                    .flex()
                    .child(div().id("before").track_focus(&self.before).size(px(20.)))
                    .child(
                        IconButton::new("caption-close", "ph:x", "Close")
                            .width(px(46.))
                            .height(px(36.))
                            .round_sides(false, false)
                            .states(StateColors::danger(theme))
                            .hover_fg(theme.on_error)
                            .window_control_area(WindowControlArea::Close)
                            .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                    )
                    .child(
                        IconButton::custom("swatch", "Accent colour", div())
                            .size(px(28.))
                            .bg(swatch_fill)
                            .states(StateColors::solid(swatch_fill))
                            .expanded(true),
                    )
                    .child(div().id("after").track_focus(&self.after).size(px(20.)))
            }
        }

        let clicks = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| CaptionHost {
            before: cx.focus_handle().tab_stop(true),
            after: cx.focus_handle().tab_stop(true),
            clicks: clicks.clone(),
        });
        let mut cx = VisualTestContext::from_window(cx.window_handle(), cx);
        let (before, after) = cx.read(|cx| {
            let h = host.read(cx);
            (h.before.clone(), h.after.clone())
        });

        cx.update(|window, cx| {
            window.focus(&before, cx);
            window.draw(cx).clear(cx);
            // Tab skips the caption button and lands on the swatch button, then `after`.
            window.focus_next(cx);
            assert!(
                !after.is_focused(window),
                "swatch button must be a Tab stop"
            );
            window.focus_next(cx);
            assert!(
                after.is_focused(window),
                "caption button must stay out of Tab order"
            );
        });

        let close_bounds = cx
            .debug_bounds("icon-button:caption-close")
            .expect("caption-close bounds");
        cx.simulate_mouse_move(close_bounds.center(), None, gpui::Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scaled = close_bounds.scale(window.scale_factor());
            let fill: gpui::Background = Theme::new(false).error.into();
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|q| q.bounds == scaled && q.background == fill),
                "hovered Close caption button must paint theme.error"
            );
        });
        cx.simulate_click(close_bounds.center(), gpui::Modifiers::none());
        assert_eq!(clicks.get(), 1);

        let swatch_bounds = cx
            .debug_bounds("icon-button:swatch")
            .expect("swatch bounds");
        cx.simulate_mouse_move(swatch_bounds.center(), None, gpui::Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scaled = swatch_bounds.scale(window.scale_factor());
            let fill: gpui::Background = Hsla::from(gpui::rgba(0x7c3aedff)).into();
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|q| q.bounds == scaled && q.background == fill),
                "hovered solid swatch button must keep its accent fill"
            );
        });
    }
}
