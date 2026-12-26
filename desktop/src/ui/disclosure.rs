#![allow(dead_code)] // Shared UI primitive for Tracks D, H, J, and K.
//! Collapsible disclosure section: Stable's `.app-disclosure` + `AppCollapsible`.
//!
//! Stateless `RenderOnce` control: the caller owns `open: bool`, supplies the
//! localized trigger label, optional trailing badge (such as a non-zero B&W
//! threshold or "Custom" marker), and body children shown when expanded.
//! Uses a permanent 1 px transparent border and inset focus ring so hover,
//! focus, and toggling never shift adjacent controls.

use super::{
    choice::Badge,
    tokens::{
        CONTROL_HEIGHT_XS, DROP_INDICATOR_HEIGHT, ICON_SIZE_XS, LINE_HEIGHT_BODY, LINE_HEIGHT_TEXT,
        OPACITY_DISABLED, RADIUS_XS, SPACE_3XL, SPACE_SM, SPACE_XS, TEXT_SIZE_BODY_SM,
        TEXT_SIZE_KICKER,
    },
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    AnyElement, App, BoxShadow, ElementId, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, RenderOnce, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative, svg,
};
use std::{cell::Cell, rc::Rc};

/// Which end of the disclosure trigger carries the caret icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaretSide {
    /// Caret before the label (`Optimize` Custom settings, `DjVu` Advanced raster).
    #[default]
    Leading,
    /// Caret on the trailing end (`Scan cleanup` Advanced & Technical details).
    Trailing,
}

type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Collapsible disclosure trigger and optional expanded body.
#[derive(IntoElement)]
pub struct Disclosure {
    id: ElementId,
    label: SharedString,
    heading_font: Option<SharedString>,
    open: bool,
    disabled: bool,
    selected: bool,
    caret_side: CaretSide,
    full_width: bool,
    badge: Option<Badge>,
    note: Option<SharedString>,
    body: Vec<AnyElement>,
    on_toggle: Option<ToggleHandler>,
}

impl Disclosure {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        open: bool,
        on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            heading_font: None,
            open,
            disabled: false,
            selected: false,
            caret_side: CaretSide::Leading,
            full_width: true,
            badge: None,
            note: None,
            body: Vec::new(),
            on_toggle: Some(Rc::new(on_toggle)),
        }
    }

    pub fn caret_side(mut self, side: CaretSide) -> Self {
        self.caret_side = side;
        self
    }

    pub fn badge(mut self, badge: Badge) -> Self {
        self.badge = Some(badge);
        self
    }

    /// A line below the closed trigger about what the section hides. It also ends the spoken name.
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Shows the focus ring for a dialog that moves its own selection.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn full_width(mut self, full_width: bool) -> Self {
        self.full_width = full_width;
        self
    }

    pub fn heading_font(mut self, font: impl Into<SharedString>) -> Self {
        self.heading_font = Some(font.into());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = AnyElement>) -> Self {
        self.body.extend(children);
        self
    }
}

impl RenderOnce for Disclosure {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let s = |v: f32| px(v * scale);

        let handle: FocusHandle = window
            .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(!self.disabled);
        let focused =
            self.selected || (handle.is_focused(window) && window.last_input_was_keyboard());
        let open = self.open;
        // Set while closed: a section that is open when it first shows does not unfold.
        let unfold = window
            .use_keyed_state((self.id.clone(), "unfold"), cx, |_, _| {
                Rc::new(Cell::new(false))
            })
            .read(cx)
            .clone();
        let height = window
            .use_keyed_state((self.id.clone(), "height"), cx, |_, _| {
                Rc::new(Cell::new(gpui::Pixels::ZERO))
            })
            .read(cx)
            .clone();
        if !open {
            unfold.set(true);
        }
        let disabled = self.disabled;
        let on_click = self.on_toggle.clone();
        let click_focus = handle.clone();
        let hover_fg = theme.strong;

        let caret = super::motion::caret(
            svg()
                .size(s(ICON_SIZE_XS))
                .flex_none()
                .text_color(theme.dimmed),
            open,
        );

        let mut label_row = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(s(SPACE_SM))
            .when(self.caret_side == CaretSide::Trailing, |el| el.flex_1())
            .child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .child(self.label.clone()),
            );
        if let Some(badge) = self.badge {
            label_row = label_row.child(badge);
        }
        let note = self.note.filter(|_| !open);
        let spoken = match &note {
            Some(note) => SharedString::from(format!("{}. {note}", self.label)),
            None => self.label,
        };

        let mut trigger = div()
            .id((self.id.clone(), "trigger"))
            .debug_selector(|| format!("{}-trigger", self.id))
            .role(Role::Button)
            .aria_label(spoken)
            .aria_expanded(open)
            .track_focus(&handle)
            .flex()
            .items_center()
            .when(self.full_width, |el| el.w_full())
            .when(self.caret_side == CaretSide::Trailing, |el| {
                el.justify_between()
            })
            .min_w_0()
            .min_h(s(CONTROL_HEIGHT_XS))
            .px(s(SPACE_XS))
            .py(s(SPACE_XS))
            .gap(s(SPACE_SM))
            .rounded(s(RADIUS_XS))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_size(s(TEXT_SIZE_BODY_SM))
            .line_height(relative(LINE_HEIGHT_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .when_some(self.heading_font, |el, font| {
                el.font_family(font)
                    .text_size(s(super::tokens::TEXT_SIZE_TITLE_LG))
                    .line_height(relative(super::tokens::LINE_HEIGHT_SNUG))
                    .font_weight(FontWeight::NORMAL)
            })
            .text_color(if disabled { theme.muted } else { theme.text })
            .when(disabled, |el| {
                el.opacity(OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(!disabled, |el| el.hover(move |st| st.text_color(hover_fg)))
            .when(focused && !disabled, |el| {
                el.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), theme.primary)
                        .spread_radius(s(DROP_INDICATOR_HEIGHT))
                        .inset(),
                ])
            })
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| {
                if disabled {
                    return;
                }
                window.focus(&click_focus, cx);
                if let Some(handler) = &on_click {
                    handler(!open, window, cx);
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
            });

        match self.caret_side {
            CaretSide::Leading => {
                trigger = trigger.child(caret).child(label_row);
            }
            CaretSide::Trailing => {
                trigger = trigger.child(label_row).child(caret);
            }
        }

        let note = note.map(|note| {
            let selector = format!("{}-note", self.id);
            div()
                .debug_selector(move || selector.clone())
                .px(s(SPACE_XS))
                .text_size(s(TEXT_SIZE_KICKER))
                .line_height(relative(LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(note)
        });

        let mut container = div()
            .id(self.id)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .child(trigger)
            .children(note);

        if open && !self.body.is_empty() {
            let body = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(SPACE_3XL))
                .gap(s(SPACE_3XL))
                .children(self.body);
            container = container.child(if unfold.get() {
                super::motion::expand(body, "unfold", height).into_any_element()
            } else {
                body.into_any_element()
            });
        }

        container
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::choice::{BadgeTone, BadgeVariant};
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    struct DisclosureHarness {
        open: bool,
    }

    impl Render for DisclosureHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.entity();
            div().p(px(12.)).w(px(300.)).child(
                Disclosure::new("adv", "Advanced", self.open, move |next, _, cx| {
                    view.update(cx, |this, cx| {
                        this.open = next;
                        cx.notify();
                    });
                })
                .caret_side(CaretSide::Trailing)
                .badge(
                    Badge::new("+2")
                        .tone(BadgeTone::Primary)
                        .variant(BadgeVariant::Subtle),
                )
                .child(
                    div()
                        .id("adv-body")
                        .debug_selector(|| "adv-body".into())
                        .child("Body"),
                ),
            )
        }
    }

    #[gpui::test]
    fn disclosure_toggles_by_click_and_keyboard_without_shifting_trigger(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(340.), px(160.)), |_, _| DisclosureHarness {
            open: false,
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        let trigger_before = cx.debug_bounds("adv-trigger").unwrap();
        assert!(cx.debug_bounds("adv-body").is_none());

        cx.simulate_click(trigger_before.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, _| h.open));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("adv-trigger").unwrap(), trigger_before);
        assert!(cx.debug_bounds("adv-body").is_some());

        // The body unfolds to its own height, in place.
        let section = |cx: &mut VisualTestContext| cx.debug_bounds("unfolding").unwrap();
        let body = cx.debug_bounds("adv-body").unwrap();
        assert!(section(&mut cx).bottom() < body.bottom());
        let mut heights = Vec::new();
        for _ in 0..20 {
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            heights.push(section(&mut cx).size.height);
            assert_eq!(cx.debug_bounds("adv-body").unwrap(), body);
        }
        assert!(heights.is_sorted() && heights[2] < heights[19]);
        assert_eq!(section(&mut cx).bottom(), body.bottom());
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);

        for (key, open) in [("space", false), ("enter", true), ("enter", false)] {
            crate::ui::switch::tests::activate_key(&mut cx, key);
            cx.run_until_parked();
            assert_eq!(view.read_with(&cx, |h, _| h.open), open, "{key}");
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("adv-trigger").unwrap(), trigger_before);
        assert!(cx.debug_bounds("adv-body").is_none());
    }
}
