//! Toggle switch: Stable's `AppSwitch` over `gpui_component::switch::Switch`.
//!
//! Stateless `RenderOnce` control: the caller owns the boolean value, passes
//! localized label/description strings, and updates state in [`Switch::press`].
use super::tokens::{self, FONT_SIZE_SM, FONT_SIZE_XS, SPACE_3XL, SPACE_3XS, TEXT_SIZE_BODY_SM};
use super::{Press, press::keep};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    App, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::{Disableable, Sizable, Size, switch::Switch as Base};

/// Switch track sizing matching Stable's `AppSwitch` (`sm`, `md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitchSize {
    Sm,
    #[default]
    Md,
}

impl SwitchSize {
    fn to_library(self) -> Size {
        match self {
            Self::Sm => Size::Small,
            Self::Md => Size::Medium,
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
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let dark = cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark);
        let theme = Theme::new(dark);
        let disabled = self.press.refused();
        let a11y_name = self
            .accessibility_label
            .clone()
            .or_else(|| self.label.clone());

        let copy_id = (self.id.clone(), "label");
        let selector = self.id.clone();
        let mut control = Base::new(self.id)
            .checked(self.checked)
            .with_size(self.size.to_library())
            .disabled(disabled)
            .color(theme.primary);

        if let Some(name) = a11y_name {
            control = control.accessibility_label(name);
        }
        if let Press::Run(action) = self.press.clone() {
            control = control.on_change(move |checked, window, cx| action(checked, window, cx));
        }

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
                    .text_size(super::font_px(cx, font_size))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if disabled { theme.muted } else { theme.text })
                    .child(label),
            );
        }
        if let Some(description) = self.description {
            copy = copy.child(
                div()
                    .text_size(super::font_px(cx, FONT_SIZE_XS))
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
pub(crate) mod tests {
    use super::*;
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

    /// A whole key press: `simulate_keystrokes` never releases the key.
    pub(crate) fn activate_key(cx: &mut VisualTestContext, key: &str) {
        let keystroke =
            cx.update(|_, cx| gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    }

    #[gpui::test]
    fn switch_toggles_via_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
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
