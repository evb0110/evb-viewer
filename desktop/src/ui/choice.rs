//! Controlled choices. The caller keeps both the checked value and the keyboard
//! cursor. gpui-component's Radio paints a checkmark and tracks a separate focus
//! handle, so build Stable's dot on its layout and theme primitives instead.

use super::tokens;
use crate::shell::settings::Settings;
use accesskit::Toggled;
use gpui::{
    App, BoxShadow, Div, ElementId, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, relative, rgba,
};
use gpui_component::{ActiveTheme, h_flex, v_flex};

type Press = Box<dyn Fn(&mut Window, &mut App)>;

/// A wrapping ghost button with Stable's inset leading accent when selected.
/// Pass it to a RadioGroup to display the same option as a labelled radio.
#[derive(IntoElement)]
pub struct ChoiceRow {
    id: ElementId,
    label: SharedString,
    selected: bool,
    keyboard_focus: bool,
    press: Press,
}

impl ChoiceRow {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        selected: bool,
        press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            selected,
            keyboard_focus: false,
            press: Box::new(press),
        }
    }

    /// Mark the standalone row under the caller's keyboard cursor. The caller keeps focus.
    pub fn keyboard_focus(mut self, active: bool) -> Self {
        self.keyboard_focus = active;
        self
    }

    fn control(self, role: Role) -> Stateful<Div> {
        h_flex()
            .debug_selector(|| self.id.to_string())
            .id(self.id)
            .role(role)
            .aria_label(self.label)
            .aria_toggled(if self.selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex_none()
            .min_w_0()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| (self.press)(window, cx))
    }
}

impl RenderOnce for ChoiceRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = cx.global::<Settings>().active.scale();
        let pad = |size: f32| px(size * scale);
        let theme = cx.theme();
        let colors = if theme.is_dark() {
            tokens::DARK
        } else {
            tokens::LIGHT
        };
        let label = self.label.clone();
        let selected = self.selected;
        let focused = self.keyboard_focus && window.last_input_was_keyboard();
        self.control(Role::Button)
            .rounded(pad(tokens::CONTROL_RADIUS))
            .px(pad(tokens::SPACE_6XL))
            .py(pad(tokens::SPACE_LG))
            .text_size(pad(tokens::TEXT_SIZE_BODY_SM))
            .line_height(relative(tokens::LINE_HEIGHT_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .when_else(
                selected,
                |row| {
                    row.bg(rgba(colors.control_active_bg))
                        .text_color(theme.primary)
                        .border_l(pad(tokens::DROP_INDICATOR_HEIGHT))
                        .border_color(theme.primary)
                        .pl(pad(tokens::SPACE_6XL - tokens::DROP_INDICATOR_HEIGHT))
                },
                |row| row.hover(move |s| s.bg(rgba(colors.chrome_hover))),
            )
            .when(focused, |row| {
                // Reserve the outline inside the padding so focus cannot reflow the label.
                row.aria_active_descendant()
                    .border(pad(tokens::DROP_INDICATOR_HEIGHT))
                    .border_color(theme.primary)
                    .px(pad(tokens::SPACE_6XL - tokens::DROP_INDICATOR_HEIGHT))
                    .py(pad(tokens::SPACE_LG - tokens::DROP_INDICATOR_HEIGHT))
            })
            .child(div().min_w_0().whitespace_normal().child(label))
    }
}

/// A vertical AppRadioGroup list, with its legend and fully clickable labels.
#[derive(IntoElement)]
pub struct RadioGroup {
    id: ElementId,
    legend: SharedString,
    active: Option<usize>,
    options: Vec<ChoiceRow>,
}

impl RadioGroup {
    pub fn new(
        id: impl Into<ElementId>,
        legend: impl Into<SharedString>,
        active: Option<usize>,
    ) -> Self {
        Self {
            id: id.into(),
            legend: legend.into(),
            active,
            options: Vec::new(),
        }
    }

    pub fn option(mut self, row: ChoiceRow) -> Self {
        self.options.push(row);
        self
    }
}

impl RenderOnce for RadioGroup {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = cx.global::<Settings>().active.scale();
        let pad = |size: f32| px(size * scale);
        let theme = cx.theme();
        let colors = if theme.is_dark() {
            tokens::DARK
        } else {
            tokens::LIGHT
        };
        v_flex()
            .id(self.id)
            .role(Role::RadioGroup)
            .aria_label(self.legend.clone())
            .flex_none()
            .gap(pad(tokens::SPACE_3XL))
            .text_size(pad(tokens::TEXT_SIZE_BODY))
            .text_color(theme.foreground)
            .line_height(pad(tokens::CONTROL_LINE_HEIGHT_SM))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(relative(tokens::LINE_HEIGHT_XS))
                    .text_color(rgba(colors.text_highlighted))
                    .child(self.legend),
            )
            .children(self.options.into_iter().enumerate().map(|(index, option)| {
                let active = self.active == Some(index);
                let label = option.label.clone();
                let circle = h_flex()
                    .debug_selector(|| format!("{}-indicator", option.id))
                    .flex_none()
                    .justify_center()
                    .rounded_full()
                    .size(pad(tokens::CONTROL_ICON_SM))
                    .when_else(
                        option.selected,
                        |circle| {
                            circle.bg(theme.primary).child(
                                div()
                                    .size(pad(tokens::SPACE_LG))
                                    .rounded_full()
                                    .bg(rgba(colors.bg)),
                            )
                        },
                        |circle| {
                            circle
                                .bg(rgba(colors.surface_overlay))
                                .border_1()
                                .border_color(theme.input)
                        },
                    )
                    .when(active, |circle| {
                        circle.shadow(vec![
                            BoxShadow::new(px(0.), px(0.), theme.primary.opacity(0.25))
                                .spread_radius(pad(tokens::FOCUS_RING_WIDTH)),
                        ])
                    });
                option
                    .control(Role::RadioButton)
                    .when(active, |row| row.aria_active_descendant())
                    .gap(pad(tokens::SPACE_3XL))
                    .child(circle)
                    .child(div().min_w_0().whitespace_normal().child(label))
            }))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        shell::settings::Settings,
        ui::{self, ChoiceRow, RadioGroup},
    };
    use gpui::{
        App, Context, IntoElement, Modifiers, ParentElement, Render, Styled, TestAppContext,
        Window, div, point, px, size,
    };
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Host(Rc<RefCell<Vec<usize>>>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let option = |index| {
                let events = self.0.clone();
                ChoiceRow::new(
                    ("choice", index),
                    "Option",
                    index != 1,
                    move |_, _: &mut App| {
                        events.borrow_mut().push(index);
                    },
                )
            };
            div()
                .flex()
                .flex_col()
                .w(px(240.))
                .child(
                    RadioGroup::new("choices", "Choices", Some(1))
                        .option(option(0))
                        .option(option(1)),
                )
                .child(option(2).keyboard_focus(true))
                .child(option(3))
        }
    }

    #[gpui::test]
    fn keyboard_outline_is_opt_in_and_click_restores_the_leading_accent(cx: &mut TestAppContext) {
        use gpui::{Edges, ScaledPixels, VisualTestContext};
        use gpui_component::ActiveTheme;

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| Host::default());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let active = cx.debug_bounds("choice-2").unwrap();
        let other = cx.debug_bounds("choice-3").unwrap();
        let check = |cx: &mut VisualTestContext, keyboard| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let scale = window.scale_factor();
                let width = ScaledPixels(2. * scale);
                let accent = Edges {
                    left: width,
                    ..Default::default()
                };
                for (bounds, widths) in [
                    (active, if keyboard { Edges::all(width) } else { accent }),
                    (other, accent),
                ] {
                    assert!(
                        window.painted_quads().iter().any(|quad| {
                            quad.bounds == bounds.scale(scale)
                                && quad.border_color == cx.theme().primary
                                && quad.border_widths == widths
                        }),
                        "expected {widths:?} at {bounds:?}"
                    );
                }
            });
        };
        cx.simulate_keystrokes("tab");
        check(cx, true);
        cx.simulate_click(active.center(), Modifiers::none());
        check(cx, false);
    }

    #[gpui::test]
    fn radio_dots_labels_and_choice_rows_dispatch_one_press_each(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, _| Host::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dot = cx.debug_bounds("choice-0-indicator").unwrap();
        let second = cx.debug_bounds("choice-1").unwrap();
        let button = cx.debug_bounds("choice-2").unwrap();
        assert_eq!(dot.size, size(px(16.), px(16.)));
        assert_eq!(second.center().y - dot.center().y, px(28.));
        cx.simulate_click(dot.center(), Modifiers::none());
        cx.simulate_click(
            second.left_center() + point(px(40.), px(0.)),
            Modifiers::none(),
        );
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*cx.read(|cx| host.read(cx).0.clone()).borrow(), [0, 1, 2]);
    }
}
