//! Structural icon-only button primitive (`ui::IconButton`).
//!
//! Every icon-only clickable (toolbar buttons, title-row buttons, sidebar
//! tabs, header actions, close/clear buttons, colour swatches) takes a
//! required localized `label` at construction time. That single label drives
//! both the accessible name (`aria_label`) and the tooltip (with optional
//! platform-formatted shortcut and disabled reason). There is no constructor
//! without a label.

use crate::{
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{
        ControlStates as _, Held, StateColors, tokens,
        tooltip::{TOOLTIP_DELAY, TooltipExt as _, arm_tooltips, dismiss_active_tooltips},
    },
};
use gpui::{
    Anchor, AnyElement, App, ClickEvent, ElementId, FocusHandle, Hsla, IntoElement, KeyDownEvent,
    MouseButton, Pixels, Role, SharedString, Window, div, prelude::*, px,
};
use std::rc::Rc;

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[allow(dead_code)]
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
    disabled_reason: SharedString,
    content: Content,
    role: Role,
    disabled: bool,
    navigates: bool,
    selected: Option<bool>,
    pressed: Option<bool>,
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
    hover_group: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    /// Creates an icon-only button with a Phosphor `icon` (`"ph:..."`) and a
    /// required localized `label` used for both `aria_label` and tooltip.
    #[allow(dead_code)]
    pub fn new(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::with_content(id, label, Content::Icon(icon))
    }

    /// Creates an icon-only control with custom visual content (for example a
    /// colour swatch or a badged icon) and a required localized `label`.
    #[allow(dead_code)]
    pub fn custom(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        content: impl IntoElement,
    ) -> Self {
        Self::with_content(id, label, Content::Custom(content.into_any_element()))
    }

    pub(crate) fn navigates(mut self) -> Self {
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
            disabled_reason: SharedString::default(),
            content,
            role: Role::Button,
            disabled: false,
            navigates: false,
            selected: None,
            pressed: None,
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
            hover_group: None,
            on_click: None,
        }
    }

    /// Appends a platform-formatted shortcut to both tooltip and `aria_keyshortcuts`.
    #[allow(dead_code)]
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    /// Overrides the visible tooltip text while keeping the constructor `label`
    /// as the accessible name (`aria_label`), for example when `aria_label`
    /// includes row context or a toggle shows a contextual hint.
    #[allow(dead_code)]
    pub fn tooltip_text(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip_label = Some(text.into());
        self
    }

    /// Sets `aria_description` on the button.
    #[allow(dead_code)]
    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Marks the control disabled; it still exposes its hover tooltip (and any
    /// `disabled_reason`) while preventing activation.
    #[allow(dead_code)]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Optional localized reason appended to the tooltip when `disabled` is true.
    #[allow(dead_code)]
    pub fn disabled_reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.disabled_reason = reason.into();
        self
    }

    /// Active styling. A tab or a choice also reports it as selected; a plain button reports
    /// nothing, so one that keeps a state uses `pressed`.
    #[allow(dead_code)]
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Toggle-button pressed state (`aria_toggled` + active styling).
    #[allow(dead_code)]
    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = Some(pressed);
        self.selected = Some(pressed);
        self
    }

    /// Overrides the default `Role::Button` (e.g. `Role::Tab` for icon-only sidebar tabs).
    #[allow(dead_code)]
    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    #[allow(dead_code)]
    pub fn size(mut self, size: Pixels) -> Self {
        self.width = Some(size);
        self.height = Some(size);
        self
    }

    #[allow(dead_code)]
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    #[allow(dead_code)]
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = Some(height);
        self
    }

    #[allow(dead_code)]
    pub fn padding_x(mut self, padding_x: Pixels) -> Self {
        self.padding_x = Some(padding_x);
        self
    }

    #[allow(dead_code)]
    pub fn icon_size(mut self, size: Pixels) -> Self {
        self.icon_size = Some(size);
        self
    }

    #[allow(dead_code)]
    pub fn radius(mut self, radius: Pixels) -> Self {
        self.radius = Some(radius);
        self
    }

    /// Rounds only the left (`(true, false)`) or right (`(false, true)`) corners.
    #[allow(dead_code)]
    pub fn round_sides(mut self, left: bool, right: bool) -> Self {
        self.round_corners = Some((left, right));
        self
    }

    #[allow(dead_code)]
    pub fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = Some(color);
        self
    }

    #[allow(dead_code)]
    pub fn bg(mut self, color: Hsla) -> Self {
        self.bg_color = Some(color);
        self
    }

    #[allow(dead_code)]
    pub fn states(mut self, states: StateColors) -> Self {
        self.states = Some(states);
        self
    }

    /// Its menu or popover is open: the look of a pressed button, for as long as that lasts.
    #[allow(dead_code)]
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    #[allow(dead_code)]
    pub fn hover_fg(mut self, color: Hsla) -> Self {
        self.hover_fg = Some(color);
        self
    }

    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub fn focus_handle(mut self, focus: FocusHandle) -> Self {
        self.focus = Some(focus);
        self
    }

    /// Activation handler wired through GPUI `.on_click` so assistive
    /// technology (AT-SPI, UIA, macOS AX) can press/invoke this control.
    #[allow(dead_code)]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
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

        let detail = if self.disabled {
            self.disabled_reason.clone()
        } else {
            SharedString::default()
        };
        let label = self.label.clone();
        let tip_text = self.tooltip_label.unwrap_or_else(|| label.clone());
        let shortcut = self.shortcut.clone();

        let keyboard_focused = self
            .focus
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window) && window.last_input_was_keyboard());

        #[cfg(test)]
        let selector = format!("icon-button:{}", self.id);
        let button = div();
        #[cfg(test)]
        let button = button.debug_selector(|| selector);
        let mut button = button
            .id(self.id)
            .role(self.role)
            .when_else(
                self.navigates && !self.disabled,
                super::navigation_cursor,
                |el| el.cursor_default(),
            )
            .aria_label(label.clone())
            .when_some(self.description.clone(), |el, desc| {
                el.aria_description(desc)
            })
            .when(!shortcut.is_empty(), |el| {
                el.aria_keyshortcuts(shortcut.clone())
            })
            // A button with a selected state offers Windows accessibility tools no press.
            .when_some(
                self.selected.filter(|_| self.role != Role::Button),
                |el, sel| el.aria_selected(sel),
            )
            .when_some(self.pressed, |el, pressed| {
                el.aria_toggled(if pressed {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
            })
            .when_some(self.focus.as_ref(), |el, handle| el.track_focus(handle))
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
            .on_hover(|entered, _, cx| {
                if *entered {
                    arm_tooltips(cx);
                }
            })
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    dismiss_active_tooltips(cx);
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
        if self.disabled {
            button = button
                .when(selected, |el| states.mark_on(el))
                .opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
        } else {
            button = button
                .keyboard_control(theme)
                .control_states_in_group(states.lifting(hover_fg), held, self.hover_group)
                .on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                });
            if let Some(handler) = self.on_click {
                button = button.on_click(move |event, window, cx| {
                    handler(event, window, cx);
                });
            }
        }

        let visual = match self.content {
            Content::Icon(icon) => super::motion::icon(icon, icon_size, ink).into_any_element(),
            Content::Custom(element) => element,
        };
        button = button.child(visual);

        if keyboard_focused && !super::menu::any_open(cx) && !super::tooltip::is_dismissed(cx) {
            let tip_label = tip_text;
            let tip_shortcut = shortcut;
            let tip_detail = detail;
            let theme_c = theme;
            button = button.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(gpui::Edges::all(px(8.)))
                        .child(super::motion::menu_in(
                            div()
                                .mt(height + px(4.))
                                .px_2p5()
                                .py_1()
                                .rounded(px(tokens::RADIUS_MD))
                                .border_1()
                                .border_color(theme_c.border)
                                .bg(theme_c.overlay)
                                .text_color(theme_c.text)
                                .text_xs()
                                .shadow_md()
                                .child(super::tooltip::tooltip_body(
                                    tip_label,
                                    tip_shortcut,
                                    tip_detail,
                                    cx,
                                )),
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
    use gpui::{Context, TestAppContext, VisualTestContext};
    use std::cell::Cell;

    struct Host {
        clicks: Rc<Cell<usize>>,
        disabled: bool,
        focus: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div().size_full().child(
                IconButton::new("test-icon-btn", "ph:floppy-disk", "Save")
                    .shortcut("⌘S")
                    .disabled(self.disabled)
                    .disabled_reason("No unsaved changes")
                    .focus_handle(self.focus.clone())
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
        }
    }

    #[gpui::test]
    fn icon_button_renders_enabled_and_disabled_with_tooltip_and_escape_dismiss(
        cx: &mut TestAppContext,
    ) {
        let clicks = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
            Host {
                clicks: clicks.clone(),
                disabled: false,
                focus: cx.focus_handle().tab_stop(true),
            }
        });
        let mut cx = VisualTestContext::from_window(cx.window_handle(), cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });

        // Escape suppresses tooltips; arm re-enables them.
        cx.update(|_, cx| {
            arm_tooltips(cx);
            assert!(!super::super::tooltip::is_dismissed(cx));
            dismiss_active_tooltips(cx);
            assert!(super::super::tooltip::is_dismissed(cx));
            arm_tooltips(cx);
            assert!(!super::super::tooltip::is_dismissed(cx));
        });

        // Disabled button renders cleanly with disabled_reason tooltip attached.
        cx.update(|window, cx| {
            host.update(cx, |h, cx| {
                h.disabled = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert_eq!(clicks.get(), 0);
    }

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
        use crate::shell::icons;
        use crate::ui::contrast;
        use gpui::rgba;

        let (_, cx) = cx.add_window_view(|_, cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
            ToggleHost
        });
        let mut cx = VisualTestContext::from_window(cx.window_handle(), cx);
        let away = gpui::point(px(400.), px(400.));

        for dark in [false, true] {
            cx.simulate_mouse_move(away, None, gpui::Modifiers::none());
            cx.update(|window, cx| {
                contrast::set(None, cx);
                cx.global_mut::<Settings>().active.dark = dark;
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
            contrast::set(Some(contrast::tests::AQUATIC), cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let bounds = cx
            .debug_bounds("icon-button:scroll-toggle")
            .expect("scroll-toggle bounds");
        cx.update(|window, cx| {
            let scaled = bounds.scale(window.scale_factor());
            let fill: gpui::Background = Theme::new(true).bar.on.into();
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|q| q.bounds == scaled && q.background == fill),
                "active button must paint contrast theme bar.on fill"
            );
            contrast::set(None, cx);
        });

        // Ordinary toggle icons keep their outline form; icons whose shape carries meaning stay.
        assert!(icons::svg("ph:scroll").is_some());
        assert!(icons::svg(concat!("ph:", "scroll-fill")).is_none());
        assert!(icons::svg("ph:star-fill").is_some());
        assert!(icons::svg("ph:eye-slash").is_some());
    }

    #[test]
    fn migrated_surfaces_route_icon_only_controls_through_ui_icon_button() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for rel in [
            "workspace/window.rs",
            "viewport/bookmarks.rs",
            "viewport/thumbnails.rs",
            "viewport/controls/view.rs",
            "assistant/panel/header.rs",
        ] {
            let source = std::fs::read_to_string(root.join(rel)).unwrap();
            assert!(
                source.contains("IconButton::"),
                "{rel} must use ui::IconButton for icon-only controls"
            );
        }
    }
}
