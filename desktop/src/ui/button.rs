//! The text button: one look for each kind, with the same hover, pressed, focus and
//! disabled states wherever it stands. `ui::Dialog` draws its footer with it.

use super::tokens;
use crate::shell::{
    settings::Settings,
    theme::{KeyboardControl as _, Theme},
};
use gpui::{
    App, BoxShadow, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, MouseButton, RenderOnce,
    Role, SharedString, TextRun, Window, div, prelude::*, px, rgba, svg,
};
use std::rc::Rc;

/// How far a held control goes past its hover colour.
const PRESSED_STEP: f32 = 0.12;

/// The fill of a control while it is held down, from the fill it has under the pointer.
pub fn pressed(hover: Hsla, theme: Theme) -> Hsla {
    Hsla {
        a: (hover.a + PRESSED_STEP).min(1.),
        ..hover.blend(theme.strong.opacity(PRESSED_STEP))
    }
}

/// A button's look and role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonKind {
    /// The action the view is for; Enter presses it in a dialog when nothing else is selected.
    Primary,
    /// Cancel and other neutral choices.
    Secondary,
    /// Neutral text on the surface, with a fill on hover only.
    Ghost,
    /// A choice that loses work or data, such as Discard.
    Danger,
    DangerGhost,
}

impl ButtonKind {
    /// The filled main button of its place.
    pub(super) fn filled(self) -> bool {
        matches!(self, Self::Primary | Self::Danger)
    }

    fn weight(self) -> FontWeight {
        if self.filled() {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        }
    }
}

/// Who holds the keyboard focus of the button.
#[derive(Clone, Copy)]
enum Keyboard {
    /// The button itself, as a tab stop.
    Own,
    /// Its dialog, which tells whether the button is the selected one.
    Dialog { selected: bool },
}

#[derive(IntoElement)]
pub struct TextButton {
    id: ElementId,
    kind: ButtonKind,
    label: SharedString,
    icon: Option<SharedString>,
    disabled: bool,
    full_width: bool,
    keyboard: Keyboard,
    on_click: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl TextButton {
    pub fn new(
        id: impl Into<ElementId>,
        kind: ButtonKind,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            label: label.into(),
            icon: None,
            disabled: false,
            full_width: false,
            keyboard: Keyboard::Own,
            on_click: Rc::new(on_click),
        }
    }

    /// Leading Phosphor icon. The label remains the button's accessible name.
    pub fn icon(mut self, path: impl Into<SharedString>) -> Self {
        self.icon = Some(path.into());
        self
    }

    pub(super) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(super) fn full_width(mut self, full_width: bool) -> Self {
        self.full_width = full_width;
        self
    }

    /// The dialog around it keeps the focus and draws the ring on its selected button.
    pub(super) fn in_dialog(mut self, selected: bool) -> Self {
        self.keyboard = Keyboard::Dialog { selected };
        self
    }

    /// The width the button takes on one line.
    pub(super) fn line_width(
        kind: ButtonKind,
        label: &SharedString,
        icon: bool,
        scale: f32,
        window: &Window,
    ) -> f32 {
        let mut font = window.text_style().font();
        font.weight = kind.weight();
        let run = TextRun {
            len: label.len(),
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = window
            .text_system()
            .shape_line(
                label.clone(),
                px(tokens::FONT_SIZE_SM * scale),
                &[run],
                None,
            )
            .width;
        let icon = if icon {
            tokens::CONTROL_ICON_MD + tokens::SPACE_3XL
        } else {
            0.
        };
        // One more pixel on each side for the border.
        f32::from(text) + (2. * tokens::SPACE_6XL + icon) * scale + 2.
    }
}

impl RenderOnce for TextButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let active = &cx.global::<Settings>().active;
        let (dark, scale) = (active.dark, active.scale());
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let color = |value: u32| -> Hsla { rgba(value).into() };
        let pad = |s: f32| px(s * scale);
        let (bg, fg, border, hover) = match self.kind {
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
            ButtonKind::Secondary => (theme.overlay, theme.text, theme.strong_border, theme.hover),
            ButtonKind::Ghost => (theme.overlay, theme.text, theme.overlay, theme.hover),
            ButtonKind::DangerGhost => (
                theme.overlay,
                theme.error,
                theme.overlay,
                theme.error.opacity(0.1),
            ),
        };
        let ring = matches!(self.keyboard, Keyboard::Dialog { selected: true });
        let selector = self.id.to_string();
        let on_click = self.on_click;
        div()
            .id(self.id)
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(self.label.clone())
            // A selected state would make UIA offer SelectionItem
            // instead of Invoke, so the ring reports focus instead.
            .when(ring, |s| s.aria_active_descendant())
            .flex()
            .items_center()
            .justify_center()
            .when(self.full_width, |s| s.w_full())
            .h(pad(tokens::CONTROL_HEIGHT_SM))
            .rounded(pad(tokens::CONTROL_RADIUS))
            .bg(bg)
            .when(
                !matches!(self.kind, ButtonKind::Ghost | ButtonKind::DangerGhost),
                |s| s.border_1().border_color(border),
            )
            .px(pad(tokens::SPACE_6XL))
            .font_weight(self.kind.weight())
            .text_color(fg)
            .text_size(pad(tokens::FONT_SIZE_SM))
            .when(ring, move |s| {
                s.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), theme.chrome).spread_radius(px(1.)),
                    BoxShadow::new(px(0.), px(0.), theme.primary)
                        .spread_radius(px(tokens::FOCUS_RING_WIDTH)),
                ])
            })
            .when(self.disabled, |s| {
                s.opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(!self.disabled, move |s| {
                s.when(matches!(self.keyboard, Keyboard::Own), |s| {
                    s.keyboard_control(theme)
                })
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed(hover, theme)))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, window, cx| on_click(window, cx))
            })
            .when_some(self.icon, |s, path| {
                s.gap(pad(tokens::SPACE_3XL)).child(
                    svg()
                        .path(path)
                        .flex_none()
                        .size(pad(tokens::CONTROL_ICON_MD))
                        .text_color(fg),
                )
            })
            .child(self.label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::IconButton;
    use gpui::{Context, Modifiers, Render, TestAppContext};
    use std::cell::Cell;

    struct Host {
        presses: Rc<Cell<usize>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let count = |presses: &Rc<Cell<usize>>| {
                let presses = presses.clone();
                move |_: &mut Window, _: &mut App| presses.set(presses.get() + 1)
            };
            let icon = count(&self.presses);
            div()
                .size_full()
                .flex()
                .items_start()
                .gap(px(20.))
                .child(TextButton::new(
                    "main",
                    ButtonKind::Primary,
                    "Save",
                    count(&self.presses),
                ))
                .child(TextButton::new(
                    "neutral",
                    ButtonKind::Secondary,
                    "Copy",
                    count(&self.presses),
                ))
                .child(
                    TextButton::new("off", ButtonKind::Primary, "Run", count(&self.presses))
                        .disabled(true),
                )
                .child(
                    IconButton::new("close", "ph:x", "Close")
                        .on_click(move |_, window, cx| icon(window, cx)),
                )
        }
    }

    /// Holding a button changes its fill once more after hover, letting go restores it and
    /// presses the button once. A disabled one does nothing.
    #[gpui::test]
    fn a_held_button_looks_pressed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let presses = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| Host {
            presses: presses.clone(),
        });
        for (index, id) in ["main", "neutral", "icon-button:close"]
            .into_iter()
            .enumerate()
        {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let at = cx.debug_bounds(id).unwrap().center();
            // The colours painted under the pointer.
            let fills = |cx: &mut gpui::VisualTestContext| {
                cx.run_until_parked();
                cx.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    window
                        .painted_quads()
                        .into_iter()
                        .filter(|quad| quad.bounds.contains(&at.scale(window.scale_factor())))
                        .map(|quad| quad.background)
                        .collect::<Vec<_>>()
                })
            };
            cx.simulate_mouse_move(at, None, Modifiers::none());
            let hovered = fills(cx);
            assert!(!hovered.is_empty(), "{id}");
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            assert!(fills(cx) != hovered, "{id} does not look pressed");
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            assert!(fills(cx) == hovered, "{id} still looks pressed");
            assert_eq!(presses.get(), index + 1);
        }
        let off = cx.debug_bounds("off").unwrap().center();
        cx.simulate_click(off, Modifiers::none());
        assert_eq!(presses.get(), 3);
    }
}
