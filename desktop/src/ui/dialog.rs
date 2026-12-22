//! Stable's `AppModal`: a themed scrim, a floating surface with a header
//! (display-serif title, muted description, close button), a scrolling body
//! and a footer of primary, secondary and destructive buttons.
//!
//! Feature code keeps its dialog state and renders `ui::Dialog` from it each
//! frame. The dialog holds the keyboard while it is open: its surface tracks
//! the caller's focus handle, so focus cannot leave it. With `keyboard` on,
//! Escape dismisses, Enter presses the selected button (else the primary one),
//! and Tab, Shift+Tab, Left and Right move the selection among the buttons.
//! A caller that already routes these keys turns `keyboard` off and passes
//! its own `selected`.

use super::{tokens, tooltip::TooltipExt as _};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, ClickEvent, ElementId, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, RenderOnce,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder, px, rgba, svg,
};
use std::rc::Rc;

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;
type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type BoundsHandler = Rc<dyn Fn(Bounds<Pixels>, &mut App)>;

/// A footer button's look and role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonKind {
    /// The action the dialog is for; Enter presses it when nothing else is selected.
    Primary,
    /// Cancel and other neutral choices.
    Secondary,
    /// Neutral text on the dialog surface, with a fill on hover only.
    Ghost,
    /// A choice that loses work or data, such as Discard.
    Danger,
}

/// One footer button.
pub struct DialogButton {
    label: SharedString,
    icon: Option<SharedString>,
    kind: ButtonKind,
    disabled: bool,
    on_press: Handler,
}

impl DialogButton {
    pub fn new(
        kind: ButtonKind,
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            icon: None,
            kind,
            disabled: false,
            on_press: Rc::new(on_press),
        }
    }

    pub fn primary(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonKind::Primary, label, on_press)
    }

    pub fn secondary(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonKind::Secondary, label, on_press)
    }

    pub fn ghost(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonKind::Ghost, label, on_press)
    }

    /// Leading Phosphor icon. The label remains the button's accessible name.
    pub fn icon(mut self, path: impl Into<SharedString>) -> Self {
        self.icon = Some(path.into());
        self
    }

    pub fn danger(
        label: impl Into<SharedString>,
        on_press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(ButtonKind::Danger, label, on_press)
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// A modal dialog over its view. Render it as the last child of the view it
/// covers (its scrim fills that view).
#[derive(IntoElement)]
pub struct Dialog {
    focus: FocusHandle,
    title: SharedString,
    description: Option<SharedString>,
    body: Vec<AnyElement>,
    buttons: Vec<DialogButton>,
    selected: Option<usize>,
    keyboard: bool,
    panel_layout: bool,
    close_ring: bool,
    width: f32,
    close_label: Option<SharedString>,
    close_icon: &'static str,
    on_dismiss: Option<Handler>,
    on_select: Option<SelectHandler>,
    on_bounds: Option<BoundsHandler>,
}

impl Dialog {
    /// `focus` is the dialog's own handle: the surface tracks it, so the
    /// keyboard stays in the dialog. `title` is also its accessible name.
    pub fn new(focus: &FocusHandle, title: impl Into<SharedString>) -> Self {
        Self {
            focus: focus.clone(),
            title: title.into(),
            description: None,
            body: Vec::new(),
            buttons: Vec::new(),
            selected: None,
            keyboard: true,
            panel_layout: false,
            close_ring: true,
            width: tokens::MODAL_MAX_WIDTH,
            close_label: None,
            close_icon: "ph:x",
            on_dismiss: None,
            on_select: None,
            on_bounds: None,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn button(mut self, button: DialogButton) -> Self {
        self.buttons.push(button);
        self
    }

    /// The selected button, drawn with the focus ring; Enter presses it.
    pub fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self
    }

    /// Whether the dialog handles Escape, Enter and the selection keys itself (default on).
    pub fn keyboard(mut self, keyboard: bool) -> Self {
        self.keyboard = keyboard;
        self
    }

    /// Keep the tighter spacing and caller-owned focus cues of non-AppModal panels.
    pub fn panel_layout(mut self) -> Self {
        self.panel_layout = true;
        self.close_ring = false;
        self
    }

    /// Suppress the initial close outline when a body control has its own focus cue.
    pub fn close_ring(mut self, show: bool) -> Self {
        self.close_ring = show;
        self
    }

    /// The surface's width before UI scale, at most the window's.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Overrides the header dismiss button icon (default `"ph:x"`, e.g. `"ph:arrow-left"` for Back).
    pub fn close_icon(mut self, icon: &'static str) -> Self {
        self.close_icon = icon;
        self
    }

    /// Escape, the close button and a press on the scrim run `on_dismiss`. The
    /// close button shows only with a `close_label`, its accessible name.
    pub fn on_dismiss(
        mut self,
        close_label: impl Into<SharedString>,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.close_label = Some(close_label.into());
        self.on_dismiss = Some(Rc::new(on_dismiss));
        self
    }

    /// The keys moved the selection to a button.
    #[allow(dead_code)]
    pub fn on_select(mut self, on_select: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }

    /// The surface's bounds once laid out, for the diagnostic log.
    pub fn on_bounds(mut self, on_bounds: impl Fn(Bounds<Pixels>, &mut App) + 'static) -> Self {
        self.on_bounds = Some(Rc::new(on_bounds));
        self
    }
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

/// The Enter target: the selected button, else the first primary one.
fn default_button(buttons: &[DialogButton], selected: Option<usize>) -> Option<usize> {
    selected
        .filter(|index| buttons.get(*index).is_some_and(|button| !button.disabled))
        .or_else(|| {
            buttons
                .iter()
                .position(|button| button.kind == ButtonKind::Primary && !button.disabled)
        })
}

/// The button the selection keys move to from `selected`.
fn step(buttons: &[DialogButton], selected: Option<usize>, back: bool) -> Option<usize> {
    let enabled: Vec<usize> = (0..buttons.len())
        .filter(|i| !buttons[*i].disabled)
        .collect();
    if enabled.is_empty() {
        return None;
    }
    let at = selected.and_then(|s| enabled.iter().position(|i| *i == s));
    let next = match (at, back) {
        (None, false) => 0,
        (None, true) => enabled.len() - 1,
        (Some(at), false) => (at + 1) % enabled.len(),
        (Some(at), true) => (at + enabled.len() - 1) % enabled.len(),
    };
    Some(enabled[next])
}

fn shadows(list: &[tokens::Shadow]) -> Vec<BoxShadow> {
    list.iter()
        .map(|shadow| BoxShadow {
            color: rgba(shadow.color).into(),
            offset: point(px(shadow.x), px(shadow.y)),
            blur_radius: px(shadow.blur),
            spread_radius: px(shadow.spread),
            inset: false,
        })
        .collect()
}

impl RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let active = &cx.global::<Settings>().active;
        let (dark, scale) = (active.dark, active.scale());
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let color = |value: u32| -> Hsla { rgba(value).into() };
        let viewport = window.viewport_size();
        let gutter = tokens::OVERLAY_VIEWPORT_GUTTER;
        let width = (self.width * scale)
            .min(f32::from(viewport.width) - gutter)
            .max(0.);
        let pad = |s: f32| px(s * scale);
        // AppModal.vue reserves a balanced scrollbar gutter on all three sections.
        let wide = viewport.width >= px(40. * tokens::FONT_SIZE_BASE);
        let short = !self.panel_layout && viewport.height <= px(320.);
        let padding = if wide {
            tokens::SPACE_16XL
        } else {
            tokens::SPACE_12XL
        };
        let inline = if self.panel_layout {
            tokens::SPACE_16XL
        } else {
            padding + tokens::SCROLLBAR_SIZE
        };
        let chrome = if short {
            tokens::SPACE_3XL
        } else {
            tokens::SPACE_12XL
        };
        let body_padding = if self.panel_layout || short {
            chrome
        } else {
            padding
        };
        let buttons = Rc::new(self.buttons);
        let selected = self.selected;

        let mut header = div()
            .id("dialog-header")
            .debug_selector(|| "dialog-header".into())
            .flex()
            .flex_none()
            .items_start()
            .gap(pad(tokens::SPACE_LG))
            .min_h(pad(tokens::OVERLAY_HEADER_HEIGHT))
            .px(pad(inline))
            .py(pad(chrome))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(pad(tokens::SPACE_SM))
                    .child(
                        div()
                            .id("dialog-title")
                            .debug_selector(|| "dialog-title".into())
                            .role(Role::Heading)
                            .font_family(super::display_font(cx))
                            .text_size(pad(tokens::TEXT_SIZE_DISPLAY))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SNUG))
                            .text_color(theme.strong)
                            .whitespace_normal()
                            .child(self.title.clone()),
                    )
                    .when_some(self.description.clone(), |column, description| {
                        column.child(
                            div()
                                .debug_selector(|| "dialog-description".into())
                                .text_size(pad(tokens::FONT_SIZE_SM))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(description),
                        )
                    }),
            );
        if let (Some(label), Some(dismiss)) = (self.close_label.clone(), self.on_dismiss.clone()) {
            let ring = self.close_ring && selected.is_none() && self.focus.is_focused(window);
            header = header.child(
                div()
                    .id("dialog-close")
                    .debug_selector(|| "dialog-close".into())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .app_tooltip(label, "")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(pad(if self.panel_layout {
                        tokens::SPACE_17XL
                    } else {
                        tokens::CONTROL_HEIGHT_SM
                    }))
                    .rounded(pad(tokens::CONTROL_RADIUS))
                    .when(ring, |button| {
                        // An outer shadow also paints behind a transparent centre.
                        button.bg(theme.overlay).shadow(vec![
                            BoxShadow::new(
                                px(0.),
                                px(0.),
                                color(palette.border_inverted).opacity(0.25),
                            )
                            .spread_radius(pad(tokens::FOCUS_RING_WIDTH)),
                        ])
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_: &ClickEvent, window, cx| dismiss(window, cx))
                    .child(
                        svg()
                            .path(self.close_icon)
                            .size(pad(if self.panel_layout {
                                tokens::CONTROL_ICON_SM
                            } else {
                                tokens::CONTROL_ICON_MD
                            }))
                            .text_color(theme.text),
                    ),
            );
        }

        let has_body = !self.body.is_empty();
        let body = div()
            .id("dialog-body")
            .debug_selector(|| "dialog-body".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(pad(tokens::SPACE_3XL))
            .overflow_y_scroll()
            .px(pad(inline))
            .py(pad(body_padding))
            .text_size(pad(tokens::FONT_SIZE_SM))
            .children(self.body);

        let footer = (!buttons.is_empty()).then(|| {
            div()
                .debug_selector(|| "dialog-footer".into())
                .flex()
                .flex_none()
                .flex_wrap()
                .justify_end()
                .gap(pad(tokens::SPACE_3XL))
                .px(pad(inline))
                .py(pad(chrome))
                .border_t_1()
                .border_color(theme.border)
                .children(buttons.iter().enumerate().map(|(index, button)| {
                    let (bg, fg, border, hover) = match button.kind {
                        ButtonKind::Primary => (
                            theme.primary,
                            color(palette.primary_fg),
                            theme.primary,
                            color(palette.primary_hover),
                        ),
                        ButtonKind::Danger => (
                            theme.error,
                            color(palette.primary_fg),
                            theme.error,
                            theme.error.opacity(0.9),
                        ),
                        ButtonKind::Secondary => {
                            (theme.overlay, theme.text, theme.strong_border, theme.hover)
                        }
                        ButtonKind::Ghost => {
                            (theme.overlay, theme.text, theme.overlay, theme.hover)
                        }
                    };
                    let press = button.on_press.clone();
                    let ring = Some(index) == selected;
                    div()
                        .id(("dialog-button", index))
                        .debug_selector(|| format!("dialog-button-{index}"))
                        .role(Role::Button)
                        .aria_label(button.label.clone())
                        .aria_selected(Some(index) == selected)
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(pad(tokens::CONTROL_HEIGHT_SM))
                        .rounded(pad(tokens::CONTROL_RADIUS))
                        .bg(bg)
                        .when(button.kind != ButtonKind::Ghost, |s| {
                            s.border_1().border_color(border)
                        })
                        .when_else(
                            button.kind == ButtonKind::Ghost || button.icon.is_some(),
                            |s| {
                                s.px(pad(tokens::SPACE_6XL))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                            },
                            |s| s.px(pad(tokens::SPACE_12XL)),
                        )
                        .text_color(fg)
                        .text_size(pad(tokens::FONT_SIZE_SM))
                        .when(ring, move |s| {
                            s.shadow(vec![
                                BoxShadow {
                                    color: theme.chrome,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(1.),
                                    inset: false,
                                },
                                BoxShadow {
                                    color: theme.primary,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(tokens::FOCUS_RING_WIDTH),
                                    inset: false,
                                },
                            ])
                        })
                        .when(button.disabled, |s| {
                            s.opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .when(!button.disabled, move |s| {
                            s.cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(move |_: &ClickEvent, window, cx| press(window, cx))
                        })
                        .when_some(button.icon.clone(), |s, path| {
                            s.gap(pad(tokens::SPACE_3XL)).child(
                                svg()
                                    .path(path)
                                    .flex_none()
                                    .size(pad(tokens::CONTROL_ICON_SM))
                                    .text_color(fg),
                            )
                        })
                        .child(button.label.clone())
                }))
        });

        let mut surface = div()
            .id(ElementId::from(SharedString::from("reader-dialog")))
            .debug_selector(|| "reader-dialog".into())
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(self.title.clone())
            .when_some(self.description, |s, description| {
                s.aria_description(description)
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .w(px(width))
            .max_w_full()
            .max_h_full()
            .rounded(pad(tokens::RADIUS_3XL))
            .bg(theme.overlay)
            .text_color(theme.text)
            .border_1()
            .border_color(theme.border)
            .shadow(shadows(palette.shadow_lg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .when(has_body, |surface| surface.child(body))
            .children(footer);
        if self.keyboard {
            let buttons = buttons.clone();
            let dismiss = self.on_dismiss.clone();
            let select = self.on_select.clone();
            surface = surface.on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let m = event.keystroke.modifiers;
                if m.control || m.platform || m.alt || event.is_held {
                    return;
                }
                match key {
                    "escape" => {
                        if let Some(dismiss) = &dismiss {
                            dismiss(window, cx);
                        }
                    }
                    "enter" => {
                        if let Some(button) = default_button(&buttons, selected) {
                            (buttons[button].on_press)(window, cx);
                        }
                    }
                    "tab" | "left" | "right" => {
                        let back = key == "left" || (key == "tab" && m.shift);
                        if let (Some(next), Some(select)) =
                            (step(&buttons, selected, back), &select)
                        {
                            select(next, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            });
        }
        let dismiss = self.on_dismiss;
        let on_bounds = self.on_bounds;
        div()
            .absolute()
            .inset_0()
            .p(px(gutter * 0.5))
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.scrim)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                if let Some(dismiss) = &dismiss {
                    dismiss(window, cx);
                }
            })
            .child(surface)
            .when_some(on_bounds, |scrim, on_bounds| {
                scrim.on_children_prepainted(move |bounds, _, cx| {
                    if let Some(surface) = bounds.first() {
                        on_bounds(*surface, cx)
                    }
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Entity, Focusable as _, Render, TestAppContext, VisualTestContext};
    use std::cell::RefCell;

    struct Host {
        focus: FocusHandle,
        selected: Option<usize>,
        panel: bool,
        seen: Rc<RefCell<Vec<String>>>,
    }

    impl gpui::Focusable for Host {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let seen = self.seen.clone();
            let log = move |what: &'static str| {
                let seen = seen.clone();
                move |_: &mut Window, _: &mut App| seen.borrow_mut().push(what.into())
            };
            let host = cx.entity();
            div().size_full().relative().child(
                Dialog::new(&self.focus, "Close window with unsaved changes?")
                    .when(self.panel, Dialog::panel_layout)
                    .description("There are unsaved changes.")
                    .child(div().debug_selector(|| "content".into()).child("Changes"))
                    .selected(self.selected)
                    .on_dismiss("Close", log("dismiss"))
                    .on_select(move |index, _, cx| {
                        host.update(cx, |host, cx| {
                            host.selected = Some(index);
                            cx.notify();
                        })
                    })
                    .button(DialogButton::ghost("Cancel", log("cancel")))
                    .button(DialogButton::danger("Discard", log("discard")).disabled(true))
                    .button(DialogButton::primary("Save", log("save")).icon("ph:floppy-disk")),
            )
        }
    }

    fn setup(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            focus: cx.focus_handle(),
            selected: None,
            panel: false,
            seen: Rc::default(),
        });
        cx.update(|window, cx| {
            let focus = host.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        (host, cx)
    }

    fn press(cx: &mut VisualTestContext, keys: &str) {
        for key in keys.split(' ') {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_keystrokes(key);
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    fn focus_outline_leaves_the_surface_visible_inside_close_and_ghost(cx: &mut TestAppContext) {
        let (_, cx) = setup(cx);
        for id in ["dialog-close", "dialog-button-0"] {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = cx.debug_bounds(id).unwrap();
            cx.update(|window, cx| {
                let surface = Theme::new(cx.global::<Settings>().active.dark).overlay;
                assert!(
                    window.painted_quads().iter().any(|quad| {
                        quad.bounds == bounds.scale(window.scale_factor())
                            && quad.background == gpui::solid_background(surface)
                    }),
                    "{id} must cover the centre of its focus shadow"
                );
            });
            press(cx, "tab");
        }
    }

    #[gpui::test]
    fn custom_panels_keep_their_original_padding_and_close_target(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        host.update(cx, |host, _| host.panel = true);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let close = cx.debug_bounds("dialog-close").unwrap();
        let body = cx.debug_bounds("dialog-body").unwrap();
        let content = cx.debug_bounds("content").unwrap();
        assert_eq!(close.size, gpui::size(px(28.), px(28.)));
        assert_eq!(content.origin - body.origin, point(px(24.), px(16.)));
        assert_eq!(content.right(), close.right());
    }

    #[gpui::test]
    fn app_modal_aligns_its_chrome_with_the_padded_body(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        cx.simulate_resize(gpui::size(px(1024.), px(684.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let close = cx.debug_bounds("dialog-close").unwrap();
        let body = cx.debug_bounds("dialog-body").unwrap();
        let content = cx.debug_bounds("content").unwrap();
        let save = cx.debug_bounds("dialog-button-2").unwrap();
        assert_eq!(close.size, gpui::size(px(32.), px(32.)));
        assert_eq!(content.top() - body.top(), px(24.));
        assert_eq!(
            content.left() - body.left(),
            px(24. + tokens::SCROLLBAR_SIZE)
        );
        assert_eq!(content.right(), close.right());
        assert_eq!(content.right(), save.right());
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            *cx.read(|cx| host.read(cx).seen.clone()).borrow(),
            ["dismiss"]
        );
    }

    /// Enter presses the primary button until the keys select another; the
    /// selection skips a disabled button and wraps; Escape dismisses.
    #[gpui::test]
    fn the_keyboard_stays_in_the_dialog_and_reaches_every_button(cx: &mut TestAppContext) {
        let (host, cx) = setup(cx);
        let seen = cx.read(|cx| host.read(cx).seen.clone());
        press(cx, "enter");
        assert_eq!(*seen.borrow(), ["save"]);
        press(cx, "tab");
        assert_eq!(cx.read(|cx| host.read(cx).selected), Some(0));
        press(cx, "tab");
        assert_eq!(
            cx.read(|cx| host.read(cx).selected),
            Some(2),
            "Discard is disabled"
        );
        press(cx, "tab");
        assert_eq!(
            cx.read(|cx| host.read(cx).selected),
            Some(0),
            "the selection wraps"
        );
        press(cx, "shift-tab enter");
        assert_eq!(*seen.borrow(), ["save", "save"]);
        press(cx, "left enter escape");
        assert_eq!(*seen.borrow(), ["save", "save", "cancel", "dismiss"]);
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        cx.update(|window, _| assert!(focus.is_focused(window), "focus never left the dialog"));
    }

    #[gpui::test]
    fn tall_dialog_keeps_wrapped_header_and_footer_visible_inside_pane(cx: &mut TestAppContext) {
        struct TallHost {
            focus: FocusHandle,
            title: String,
            description: String,
        }
        impl Render for TallHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let mut rows = div().flex().flex_col().gap(px(8.));
                for i in 0..24 {
                    rows = rows.child(div().h(px(48.)).child(format!("Row {i}")));
                }
                // Simulate a 40px tab bar above the viewer pane so the scrim container
                // is shorter than the window viewport.
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_none().h(px(40.)))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .debug_selector(|| "pane-container".into())
                            .child(
                                Dialog::new(&self.focus, self.title.clone())
                                    .description(self.description.clone())
                                    .width(580.)
                                    .on_dismiss("Close", |_, _| {})
                                    .child(rows)
                                    .button(DialogButton::primary("Apply", |_, _| {}))
                                    .button(DialogButton::secondary("Close", |_, _| {})),
                            ),
                    )
            }
        }

        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| TallHost {
            focus: cx.focus_handle(),
            title: "Привести страницы к одному размеру".into(),
            description:
                "Задаёт всем страницам один размер. Текст и изображения сохраняют исходное качество."
                    .into(),
        });

        let cases = [
            (
                "ru",
                "Привести страницы к одному размеру",
                "Задаёт всем страницам один размер. Текст и изображения сохраняют исходное качество.",
            ),
            (
                "de",
                "Alle Seiten auf dieselbe Größe bringen",
                "Bringt alle Seiten auf dieselbe Größe. Text und Bilder behalten ihre volle Qualität.",
            ),
            (
                "fr",
                "Donner la même taille à toutes les pages",
                "Donne à toutes les pages la même taille. Le texte et les images gardent toute leur qualité.",
            ),
        ];

        for scale_index in [1usize, 4usize] {
            // 1 = default (1.0x), 4 = large (1.25x)
            cx.update(|_, cx| {
                Settings::set_preference(
                    crate::shell::settings::PreferenceEdit::UiScale(scale_index),
                    cx,
                );
            });
            for (lang, title, desc) in cases {
                host.update(cx, |host, cx| {
                    host.title = title.into();
                    host.description = desc.into();
                    cx.notify();
                });
                cx.simulate_resize(gpui::size(px(1000.), px(700.)));
                cx.update(|window, cx| window.draw(cx).clear(cx));

                let pane = cx.debug_bounds("pane-container").unwrap();
                let dialog = cx.debug_bounds("reader-dialog").unwrap();
                let header = cx.debug_bounds("dialog-header").unwrap();
                let description = cx.debug_bounds("dialog-description").unwrap();
                let body = cx.debug_bounds("dialog-body").unwrap();
                let footer = cx.debug_bounds("dialog-footer").unwrap();
                let apply = cx.debug_bounds("dialog-button-0").unwrap();
                let close = cx.debug_bounds("dialog-button-1").unwrap();

                assert!(
                    dialog.top() >= pane.top() && dialog.bottom() <= pane.bottom(),
                    "{lang} scale={scale_index}: dialog {dialog:?} overflows pane {pane:?}"
                );
                assert!(
                    description.bottom() <= header.bottom(),
                    "{lang} scale={scale_index}: description {description:?} crosses header {header:?}"
                );
                assert!(
                    header.bottom() <= body.top() + px(1.),
                    "{lang} scale={scale_index}: header {header:?} overlaps body {body:?}"
                );
                assert!(
                    body.bottom() <= footer.top() + px(1.),
                    "{lang} scale={scale_index}: body {body:?} overlaps footer {footer:?}"
                );
                assert!(
                    apply.bottom() <= footer.bottom() && footer.bottom() <= dialog.bottom(),
                    "{lang} scale={scale_index}: apply {apply:?} / footer {footer:?} clipped by dialog {dialog:?}"
                );
                assert!(
                    close.bottom() <= pane.bottom(),
                    "{lang} scale={scale_index}: close {close:?} clipped by pane {pane:?}"
                );
            }
        }
    }
}
