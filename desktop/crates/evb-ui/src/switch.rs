//! Toggle switch: Stable's `AppSwitch`, a pill track with a travelling thumb.
//!
//! Stateless `RenderOnce` control: the caller owns the boolean value, passes
//! localized label/description strings, and updates state in [`Switch::press`].
use crate::press::keep;
use crate::tokens::{self, FONT_SIZE_SM, FONT_SIZE_XS, SPACE_3XL, SPACE_3XS, TEXT_SIZE_BODY_SM};
use crate::{Look, Press, Theme};
use gpui::{
    App, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
    transparent_black,
};
use gpui_base::{Spring, Switch as Base, spring};
use std::time::Duration;

/// Switch track sizing matching Stable's `AppSwitch` (`sm`, `md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitchSize {
    Sm,
    #[default]
    Md,
}

impl SwitchSize {
    /// The track's width and height, and the thumb's side.
    fn track(self) -> (f32, f32, f32) {
        match self {
            Self::Sm => (28., 16., 12.),
            Self::Md => (36., 20., 16.),
        }
    }

    fn label_font_size(self) -> f32 {
        match self {
            Self::Sm => TEXT_SIZE_BODY_SM,
            Self::Md => FONT_SIZE_SM,
        }
    }
}

/// Stable's `AppSwitch`: pill track + thumb with optional label and description.
#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    checked: bool,
    size: SwitchSize,
    label: Option<SharedString>,
    description: Option<SharedString>,
    accessibility_label: Option<SharedString>,
    press: Press<bool>,
}

impl Switch {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            size: SwitchSize::Md,
            label: None,
            description: None,
            accessibility_label: None,
            press: Press::Refused(None),
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    pub fn size(mut self, size: SwitchSize) -> Self {
        self.size = size;
        self
    }

    /// What the new state does, or that it cannot be changed now.
    pub fn press(mut self, press: Press<bool>) -> Self {
        self.press = press;
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let look = Look::of(cx);
        let dark = look.dark;
        let theme = Theme::new(dark);
        let disabled = self.press.refused();
        let a11y_name = self
            .accessibility_label
            .clone()
            .or_else(|| self.label.clone());

        let copy_id = (self.id.clone(), "label");
        let selector = self.id.clone();
        let focus = window
            .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let ring = focus.is_focused(window) && window.last_input_was_keyboard();
        let (width, height, thumb) = self.size.track();
        // The spring owns the thumb's place, so a second press turns it around where it is.
        let travel = spring(
            (self.id.clone(), "thumb"),
            px(if self.checked { width - thumb - 4. } else { 0. }),
            Spring::new(Duration::from_millis(280))
                .with_damping(0.85)
                .with_epsilon(0.1)
                .with_travel(!disabled),
            window,
            cx,
        );
        let fill = if self.checked {
            theme.primary
        } else {
            theme.bg_accented
        };
        let track = div()
            .flex()
            .relative()
            .flex_none()
            .items_center()
            .w(px(width))
            .h(px(height))
            .rounded(px(height))
            // The ring tints this border, which keeps it visible on an unchecked track.
            .border_1()
            .border_color(transparent_black())
            .p(px(1.))
            // Only the track fades, or it would show through the thumb.
            .bg(if disabled { fill.opacity(0.5) } else { fill })
            .when(ring, |track| {
                // A band and not a shadow: a shadow keeps the track's own corner radius.
                track.border_color(theme.primary).child(
                    div()
                        .absolute()
                        .inset(px(-4.))
                        .rounded(px(height))
                        .border(px(3.))
                        .border_color(theme.primary.opacity(0.5)),
                )
            })
            .child(
                div()
                    .left(travel)
                    .size(px(thumb))
                    .rounded(px(height))
                    .bg(theme.chrome),
            );
        let press = self.press.clone();
        let control = Base::new(self.id)
            .checked(self.checked)
            .disabled(disabled)
            .when_some(a11y_name, |control, name| control.accessibility_label(name))
            .when(!disabled, |control| {
                control.on_change(move |next, _, window, cx| press.go(&next, window, cx))
            })
            .track_focus(&focus)
            .flex()
            .items_start()
            .child(track);

        let has_copy = self.label.is_some() || self.description.is_some();
        if !has_copy {
            return div()
                .flex()
                .items_center()
                .when(disabled, keep)
                .child(control);
        }

        let font_size = self.size.label_font_size();
        let checked = self.checked;
        let press = self.press;
        let mut copy = div()
            .flex()
            .flex_col()
            .gap(px(SPACE_3XS))
            .ml(px(SPACE_3XL))
            .min_w_0();

        if let Some(label) = self.label {
            copy = copy.child(
                div()
                    .text_size(look.font_px(font_size))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if disabled { theme.muted } else { theme.text })
                    .child(label),
            );
        }
        if let Some(description) = self.description {
            copy = copy.child(
                div()
                    .id("description")
                    .role(Role::Label)
                    .aria_label(description.clone())
                    .aria_value(description.clone())
                    .text_size(look.font_px(FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .child(description),
            );
        }

        div()
            .flex()
            .items_start()
            .when(disabled, keep)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(tokens::CONTROL_ICON_SM))
                    .debug_selector(move || selector.to_string())
                    .child(control),
            )
            .child(
                copy.id(copy_id)
                    .when(disabled, |el| el.opacity(0.75))
                    .on_click(move |_, window, cx| press.go(&!checked, window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::press::activate_key;
    use gpui::{Context, Render, TestAppContext, VisualTestContext, size};
    use std::{cell::Cell, rc::Rc};

    struct SwitchHarness {
        checked: bool,
        toggles: Rc<Cell<usize>>,
    }

    impl Render for SwitchHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            let toggles = self.toggles.clone();
            div().p(px(12.)).child(
                Switch::new("test-switch", self.checked)
                    .label("Use the system title bar")
                    .description("Applied to new windows")
                    .size(SwitchSize::Sm)
                    .press(Press::run(move |&next, _, cx| {
                        toggles.set(toggles.get() + 1);
                        view.update(cx, |this, cx| {
                            this.checked = next;
                            cx.notify();
                        });
                    })),
            )
        }
    }

    #[gpui::test]
    fn switch_toggles_via_keyboard(cx: &mut TestAppContext) {
        let toggles = Rc::new(Cell::new(0));
        let toggles_init = toggles.clone();
        let handle = cx.open_window(size(px(360.), px(120.)), move |_, _| SwitchHarness {
            checked: false,
            toggles: toggles_init,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Focus next tab stop (the switch), Space toggles it on, Enter toggles it off.
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        activate_key(&mut cx, "space");
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.checked));
        assert_eq!(toggles.get(), 1);

        cx.update(|window, cx| window.draw(cx).clear(cx));
        activate_key(&mut cx, "enter");
        cx.run_until_parked();
        assert!(!view.read_with(&cx, |h, _| h.checked));
        assert_eq!(toggles.get(), 2);

        assert_eq!(SwitchSize::Sm.label_font_size(), TEXT_SIZE_BODY_SM);
    }
}
