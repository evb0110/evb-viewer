//! Tri-state checkbox: Stable's `AppCheckbox` (`sm`/`md` sizes, light and dark).
//!
//! Stateless `RenderOnce` control: the caller owns the [`CheckboxState`]
//! (`Unchecked`, `Checked`, or `Indeterminate`), passes a localized label,
//! and updates state in [`Checkbox::on_change`].
//! Clicking or pressing Space on `Indeterminate` emits `true`, matching Stable.

use super::tokens::{
    CONTROL_ICON_MD, CONTROL_ICON_SM, CONTROL_ICON_XS, FOCUS_RING_WIDTH, FONT_SIZE_SM,
    FONT_SIZE_XS, ICON_SIZE_XS, LINE_HEIGHT_SM, LINE_HEIGHT_XS, OPACITY_DISABLED, RADIUS_XS,
    SPACE_3XL, SPACE_3XS,
};
use crate::shell::{settings::Settings, theme::Theme};
use accesskit::Toggled;
use gpui::{
    App, BoxShadow, ElementId, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, RenderOnce, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative, rgba,
    svg,
};
use std::rc::Rc;

/// Tri-state value for [`Checkbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckboxState {
    #[default]
    Unchecked,
    Checked,
    Indeterminate,
}

impl CheckboxState {
    fn toggled(self) -> Toggled {
        match self {
            Self::Unchecked => Toggled::False,
            Self::Checked => Toggled::True,
            Self::Indeterminate => Toggled::Mixed,
        }
    }

    fn next_checked(self) -> bool {
        match self {
            Self::Unchecked | Self::Indeterminate => true,
            Self::Checked => false,
        }
    }
}

impl From<bool> for CheckboxState {
    fn from(checked: bool) -> Self {
        if checked {
            Self::Checked
        } else {
            Self::Unchecked
        }
    }
}

/// Box and typography sizing matching Stable's `AppCheckbox` (`sm`, `md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckboxSize {
    Sm,
    #[default]
    Md,
}

impl CheckboxSize {
    fn container_height(self) -> f32 {
        match self {
            Self::Sm => CONTROL_ICON_SM,
            Self::Md => CONTROL_ICON_MD,
        }
    }

    fn box_size(self) -> f32 {
        match self {
            Self::Sm => ICON_SIZE_XS,
            Self::Md => CONTROL_ICON_SM,
        }
    }

    fn icon_size(self) -> f32 {
        match self {
            Self::Sm => CONTROL_ICON_XS,
            Self::Md => ICON_SIZE_XS,
        }
    }

    fn font_size(self) -> f32 {
        match self {
            Self::Sm => FONT_SIZE_XS,
            Self::Md => FONT_SIZE_SM,
        }
    }

    fn line_height(self) -> f32 {
        match self {
            Self::Sm => LINE_HEIGHT_XS,
            Self::Md => LINE_HEIGHT_SM,
        }
    }
}

type ChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Stable's `AppCheckbox`: tri-state box + label.
#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    state: CheckboxState,
    size: CheckboxSize,
    disabled: bool,
    label: Option<SharedString>,
    focus_handle: Option<FocusHandle>,
    on_change: Option<ChangeHandler>,
}

impl Checkbox {
    pub fn new(id: impl Into<ElementId>, state: impl Into<CheckboxState>) -> Self {
        Self {
            id: id.into(),
            state: state.into(),
            size: CheckboxSize::Md,
            disabled: false,
            label: None,
            focus_handle: None,
            on_change: None,
        }
    }

    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn size(mut self, size: CheckboxSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let s = |v: f32| px(v * scale);

        let handle: FocusHandle = self
            .focus_handle
            .unwrap_or_else(|| {
                window
                    .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
                    .read(cx)
                    .clone()
            })
            .tab_stop(!self.disabled);
        let focused = handle.is_focused(window) && window.last_input_was_keyboard();
        let state = self.state;
        let disabled = self.disabled;
        let active_fill = state != CheckboxState::Unchecked;

        let (fill_bg, check_fg, focus_border): (Hsla, Hsla, Hsla) = (
            theme.primary,
            rgba(palette.primary_fg).into(),
            theme.primary,
        );

        let box_border = if active_fill {
            fill_bg
        } else if focused && !disabled {
            focus_border
        } else {
            theme.strong_border
        };

        let box_el = div()
            .debug_selector(|| format!("{}-box", self.id))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(s(self.size.box_size()))
            .rounded(s(RADIUS_XS))
            .border_1()
            .border_color(box_border)
            .bg(if active_fill { fill_bg } else { theme.chrome })
            .when(focused && !disabled, |el| {
                el.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), focus_border.opacity(0.25))
                        .spread_radius(s(FOCUS_RING_WIDTH)),
                ])
            })
            .when(active_fill, |el| {
                let icon = if state == CheckboxState::Indeterminate {
                    "ph:minus"
                } else {
                    "ph:check"
                };
                el.child(
                    svg()
                        .path(icon)
                        .size(s(self.size.icon_size()))
                        .flex_none()
                        .text_color(check_fg),
                )
            });

        let a11y_label = self.label.clone().unwrap_or_default();
        let on_click = self.on_change.clone();
        let click_focus = handle.clone();

        let mut root = div()
            .id(self.id.clone())
            .debug_selector(|| self.id.to_string())
            .role(Role::CheckBox)
            .aria_label(a11y_label)
            .aria_toggled(state.toggled())
            .track_focus(&handle)
            .flex()
            .items_start()
            .min_w_0()
            .when(disabled, |el| {
                el.opacity(OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| {
                if disabled {
                    return;
                }
                window.focus(&click_focus, cx);
                if let Some(handler) = &on_click {
                    handler(state.next_checked(), window, cx);
                }
            })
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if disabled {
                    return;
                }
                // GPUI makes the click itself when the key is released.
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(s(self.size.container_height()))
                    .child(box_el),
            );

        if let Some(label) = self.label {
            let copy = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .ml(s(SPACE_3XL))
                .gap(s(SPACE_3XS))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(s(self.size.font_size()))
                        .line_height(relative(self.size.line_height()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if disabled { theme.muted } else { theme.text })
                        .child(label),
                );
            root = root.child(copy);
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    struct CheckboxHarness {
        state: CheckboxState,
    }

    impl Render for CheckboxHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .w(px(320.))
                .child(
                    Checkbox::new("cb-tri", self.state)
                        .label("Crop margins")
                        .on_change(move |next, _, cx| {
                            view.update(cx, |this, cx| {
                                this.state = CheckboxState::from(next);
                                cx.notify();
                            });
                        }),
                )
        }
    }

    #[gpui::test]
    fn checkbox_toggles_tri_state_by_click_and_space_without_shifting(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(360.), px(220.)), |_, _| CheckboxHarness {
            state: CheckboxState::Indeterminate,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let before = cx.debug_bounds("cb-tri").unwrap();

        // Clicking an indeterminate checkbox checks it, without changing layout bounds.
        cx.simulate_click(before.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.state), CheckboxState::Checked);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("cb-tri").unwrap(), before);

        // Space toggles the focused checkbox to unchecked without shifting layout.
        crate::ui::switch::tests::activate_key(&mut cx, "space");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |h, _| h.state),
            CheckboxState::Unchecked
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("cb-tri").unwrap(), before);
    }
}
