#![allow(dead_code)] // Shared UI primitive for Tracks D, H, J, and K.
//! Anchored floating popover: Stable's `AppPopover`.
//!
//! Built on GPUI's `deferred(anchored().snap_to_window_with_margin(..))` at the
//! standard floating layer priority (`100`), matching `ui::Menu` and `ui::Select`.
//! Saves focus on open, restores trigger focus on Escape or `close(true, ..)`,
//! dismisses on outside click without double-toggling clicks on the trigger,
//! and suppresses active tooltips while open.

use super::{
    tokens::{RADIUS_MD, SPACE_3XL},
    tooltip::dismiss_active_tooltips,
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, BoxShadow, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Pixels, Point, RenderOnce, Role, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, anchored, canvas, deferred, div, point, px, rgba,
};
use std::{cell::Cell, rc::Rc};

const POPOVER_PRIORITY: usize = 100;
/// 8 px at 1.0x, matching Stable `AppPopover.vue` (`sideOffset: 8, collisionPadding: 8`).
const POPOVER_OFFSET_DEFAULT: f32 = SPACE_3XL;
const POPOVER_MARGIN: f32 = SPACE_3XL;

/// Which edge of the trigger the popover opens beside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopoverSide {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

/// How the popover aligns along the trigger edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopoverAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Emitted whenever a [`Popover`] closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopoverClosed;

/// Owned open/focus/bounds state for an anchored popover.
pub struct Popover {
    open: bool,
    content_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    focus_out: Option<Subscription>,
}

impl EventEmitter<PopoverClosed> for Popover {}

impl Focusable for Popover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.content_focus.clone()
    }
}

impl Popover {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            open: false,
            content_focus: cx.focus_handle(),
            return_focus: None,
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            focus_out: None,
        })
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            return;
        }
        self.return_focus = window.focused(cx);
        self.open = true;
        self.focus_out =
            Some(
                cx.on_focus_out(&self.content_focus, window, |this, _, window, cx| {
                    if !this.open {
                        return;
                    }
                    // Let a pointer click on the trigger toggle via its own click handler
                    // instead of closing on mouse-down and reopening on mouse-up.
                    if !window.last_input_was_keyboard()
                        && this.trigger_bounds.get().contains(&window.mouse_position())
                    {
                        return;
                    }
                    this.close(false, window, cx);
                }),
            );
        dismiss_active_tooltips(cx);
        window.focus(&self.content_focus, cx);
        cx.notify();
    }

    pub fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.focus_out = None;
        let previous = self.return_focus.take();
        if restore_focus && let Some(handle) = previous {
            window.focus(&handle, cx);
        }
        cx.emit(PopoverClosed);
        cx.notify();
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(true, window, cx);
        } else {
            self.open(window, cx);
        }
    }
}

/// Renders a trigger paired with its anchored [`Popover`] overlay.
pub fn popover(
    entity: &Entity<Popover>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    trigger: impl IntoElement,
    content: impl IntoElement,
    _cx: &App,
) -> PopoverElement {
    PopoverElement {
        entity: entity.clone(),
        id: id.into(),
        label: label.into(),
        trigger: trigger.into_any_element(),
        focus_tip: None,
        content: content.into_any_element(),
        side: PopoverSide::Bottom,
        align: PopoverAlign::Start,
        offset: None,
        role: Role::Dialog,
        disabled: false,
        on_key_down: None,
    }
}

type PopoverKeyHandler = Rc<dyn Fn(&KeyDownEvent, &mut Window, &mut App)>;

/// Builder element returned by [`popover`].
#[derive(IntoElement)]
pub struct PopoverElement {
    entity: Entity<Popover>,
    id: ElementId,
    label: SharedString,
    trigger: AnyElement,
    focus_tip: Option<(FocusHandle, SharedString)>,
    content: AnyElement,
    side: PopoverSide,
    align: PopoverAlign,
    offset: Option<Pixels>,
    role: Role,
    disabled: bool,
    on_key_down: Option<PopoverKeyHandler>,
}

impl PopoverElement {
    pub fn focus_tooltip(mut self, focus: &FocusHandle, text: impl Into<SharedString>) -> Self {
        self.focus_tip = Some((focus.clone(), text.into()));
        self
    }

    pub fn side(mut self, side: PopoverSide) -> Self {
        self.side = side;
        self
    }

    pub fn align(mut self, align: PopoverAlign) -> Self {
        self.align = align;
        self
    }

    pub fn offset(mut self, offset: Pixels) -> Self {
        self.offset = Some(offset);
        self
    }

    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_key_down(
        mut self,
        handler: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_key_down = Some(Rc::new(handler));
        self
    }
}

fn anchor_position_and_corner(
    trigger: Bounds<Pixels>,
    side: PopoverSide,
    align: PopoverAlign,
    offset: Pixels,
) -> (Point<Pixels>, Anchor) {
    let center_x = trigger.origin.x + trigger.size.width / 2.0;
    let center_y = trigger.origin.y + trigger.size.height / 2.0;
    match (side, align) {
        (PopoverSide::Bottom, PopoverAlign::Start) => (
            point(trigger.origin.x, trigger.bottom() + offset),
            Anchor::TopLeft,
        ),
        (PopoverSide::Bottom, PopoverAlign::Center) => (
            point(center_x, trigger.bottom() + offset),
            Anchor::TopCenter,
        ),
        (PopoverSide::Bottom, PopoverAlign::End) => (
            point(trigger.right(), trigger.bottom() + offset),
            Anchor::TopRight,
        ),
        (PopoverSide::Top, PopoverAlign::Start) => (
            point(trigger.origin.x, trigger.origin.y - offset),
            Anchor::BottomLeft,
        ),
        (PopoverSide::Top, PopoverAlign::Center) => (
            point(center_x, trigger.origin.y - offset),
            Anchor::BottomCenter,
        ),
        (PopoverSide::Top, PopoverAlign::End) => (
            point(trigger.right(), trigger.origin.y - offset),
            Anchor::BottomRight,
        ),
        (PopoverSide::Left, PopoverAlign::Start) => (
            point(trigger.origin.x - offset, trigger.origin.y),
            Anchor::TopRight,
        ),
        (PopoverSide::Left, PopoverAlign::Center) => (
            point(trigger.origin.x - offset, center_y),
            Anchor::RightCenter,
        ),
        (PopoverSide::Left, PopoverAlign::End) => (
            point(trigger.origin.x - offset, trigger.bottom()),
            Anchor::BottomRight,
        ),
        (PopoverSide::Right, PopoverAlign::Start) => (
            point(trigger.right() + offset, trigger.origin.y),
            Anchor::TopLeft,
        ),
        (PopoverSide::Right, PopoverAlign::Center) => (
            point(trigger.right() + offset, center_y),
            Anchor::LeftCenter,
        ),
        (PopoverSide::Right, PopoverAlign::End) => (
            point(trigger.right() + offset, trigger.bottom()),
            Anchor::BottomLeft,
        ),
    }
}

impl RenderOnce for PopoverElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let offset = self
            .offset
            .unwrap_or_else(|| px(POPOVER_OFFSET_DEFAULT * scale));

        let read = self.entity.read(cx);
        let is_open = read.open && !self.disabled;
        let content_focus = read.content_focus.clone();
        let trigger_bounds_cell = read.trigger_bounds.clone();
        let trigger_bounds = trigger_bounds_cell.get();
        let probe_bounds = trigger_bounds_cell.clone();

        let mut wrapper = div()
            .id(self.id.clone())
            .relative()
            .min_w_0()
            .max_w_full()
            .child(self.trigger)
            .child(
                canvas(
                    move |bounds, _, _| probe_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        if let Some((focus, text)) = self.focus_tip
            && !is_open
            && focus.is_focused(window)
            && window.last_input_was_keyboard()
        {
            wrapper = wrapper.children(super::tooltip::focus_tooltip_overlay(
                text,
                "".into(),
                "".into(),
                trigger_bounds,
                cx,
            ));
        }

        if is_open {
            let (anchor_pos, anchor_corner) =
                anchor_position_and_corner(trigger_bounds, self.side, self.align, offset);
            let dismiss_entity = self.entity.clone();
            let dismiss_bounds = trigger_bounds_cell.clone();
            let key_entity = self.entity.clone();
            let on_key_down = self.on_key_down;

            let shadows: Vec<BoxShadow> = palette
                .shadow_popup
                .iter()
                .map(|sh| BoxShadow {
                    color: rgba(sh.color).into(),
                    offset: point(px(sh.x), px(sh.y)),
                    blur_radius: px(sh.blur),
                    spread_radius: px(sh.spread),
                    inset: false,
                })
                .collect();

            let surface = div()
                .id((self.id.clone(), "content"))
                .debug_selector(|| format!("{}-content", self.id))
                .role(self.role)
                .aria_label(self.label)
                .track_focus(&content_focus)
                .occlude()
                .rounded(px(RADIUS_MD * scale))
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.border)
                .shadow(shadows)
                .on_mouse_down_out(move |event, window, cx| {
                    if dismiss_bounds.get().contains(&event.position) {
                        return;
                    }
                    dismiss_entity.update(cx, |this, cx| this.close(false, window, cx));
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key.as_str() == "escape" {
                        cx.stop_propagation();
                        key_entity.update(cx, |this, cx| this.close(true, window, cx));
                        return;
                    }
                    if let Some(handler) = &on_key_down {
                        handler(event, window, cx);
                    }
                })
                .child(self.content);

            wrapper = wrapper.child(
                deferred(
                    anchored()
                        .position(anchor_pos)
                        .anchor(anchor_corner)
                        .snap_to_window_with_margin(px(POPOVER_MARGIN * scale))
                        .child(super::motion::menu_in(surface, "popover-in")),
                )
                .with_priority(POPOVER_PRIORITY),
            );
        }

        wrapper
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};

    struct PopoverHarness {
        popover: Entity<Popover>,
        trigger_focus: FocusHandle,
        closed_count: usize,
    }

    impl Render for PopoverHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pop = self.popover.clone();
            let trigger = div()
                .id("pop-trigger")
                .debug_selector(|| "pop-trigger".into())
                .role(Role::Button)
                .aria_label("Open details")
                .aria_expanded(self.popover.read(cx).is_open())
                .track_focus(&self.trigger_focus)
                .px(px(8.))
                .py(px(4.))
                .on_click(move |_, window, cx| {
                    pop.update(cx, |p, cx| p.toggle(window, cx));
                })
                .child("Details");

            div().p(px(16.)).size_full().child(
                popover(
                    &self.popover,
                    "details-pop",
                    "Details",
                    trigger,
                    div().p(px(12.)).child("Rasterized pages"),
                    cx,
                )
                .side(PopoverSide::Bottom)
                .align(PopoverAlign::Start),
            )
        }
    }

    #[gpui::test]
    fn popover_opens_closes_on_escape_and_restores_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(320.), px(220.)), |_, cx| {
            let pop = Popover::new(cx);
            let trigger_focus = cx.focus_handle().tab_stop(true);
            cx.subscribe(
                &pop,
                |this: &mut PopoverHarness, _, _: &PopoverClosed, cx| {
                    this.closed_count += 1;
                    cx.notify();
                },
            )
            .detach();
            PopoverHarness {
                popover: pop,
                trigger_focus,
                closed_count: 0,
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        assert!(cx.debug_bounds("details-pop-content").is_none());
        let trigger = cx.debug_bounds("pop-trigger").unwrap();
        cx.update(|window, cx| {
            let fh = view.read(cx).trigger_focus.clone();
            window.focus(&fh, cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));
        assert!(cx.debug_bounds("details-pop-content").is_some());
        // Trigger stays in exact same position when popover opens.
        assert_eq!(cx.debug_bounds("pop-trigger").unwrap(), trigger);

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));
        assert_eq!(view.read_with(&cx, |h, _| h.closed_count), 1);
        assert!(cx.update(|window, cx| view.read(cx).trigger_focus.is_focused(window)));

        // Reopen and dismiss via outside click.
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));
        cx.simulate_click(point(px(300.), px(200.)), Modifiers::none());
        cx.run_until_parked();
        assert!(!view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));
        assert_eq!(view.read_with(&cx, |h, _| h.closed_count), 2);
    }

    #[test]
    fn left_and_right_center_use_center_anchors() {
        let trigger = Bounds::new(point(px(100.), px(100.)), size(px(40.), px(32.)));
        assert_eq!(
            anchor_position_and_corner(trigger, PopoverSide::Left, PopoverAlign::Center, px(8.)),
            (point(px(92.), px(116.)), Anchor::RightCenter)
        );
        assert_eq!(
            anchor_position_and_corner(trigger, PopoverSide::Right, PopoverAlign::Center, px(8.)),
            (point(px(148.), px(116.)), Anchor::LeftCenter)
        );
    }

    struct PopoverTabHarness {
        popover: Entity<Popover>,
        trigger_focus: FocusHandle,
        inside_focus: FocusHandle,
        outside_focus: FocusHandle,
    }

    impl Render for PopoverTabHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pop = self.popover.clone();
            let trigger = div()
                .id("tab-trigger")
                .debug_selector(|| "tab-trigger".into())
                .track_focus(&self.trigger_focus)
                .on_click(move |_, window, cx| {
                    pop.update(cx, |p, cx| p.toggle(window, cx));
                })
                .child("Open");
            let inside = div()
                .id("tab-inside")
                .debug_selector(|| "tab-inside".into())
                .track_focus(&self.inside_focus)
                .child("Inside");
            let outside = div()
                .id("tab-outside")
                .debug_selector(|| "tab-outside".into())
                .track_focus(&self.outside_focus)
                .child("Outside");

            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(16.))
                .size_full()
                .on_key_down(|event: &KeyDownEvent, window, cx| {
                    let m = event.keystroke.modifiers;
                    if event.keystroke.key == "tab"
                        && !m.control
                        && !m.platform
                        && !m.alt
                        && !m.function
                    {
                        if m.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        cx.stop_propagation();
                    }
                })
                .child(popover(
                    &self.popover,
                    "tab-pop",
                    "Tab details",
                    trigger,
                    div().p(px(8.)).child(inside),
                    cx,
                ))
                .child(outside)
        }
    }

    #[gpui::test]
    fn tab_stays_open_inside_popover_and_closes_when_focus_leaves(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let handle = cx.open_window(size(px(320.), px(220.)), |_, cx| PopoverTabHarness {
            popover: Popover::new(cx),
            trigger_focus: cx.focus_handle().tab_stop(true),
            inside_focus: cx.focus_handle().tab_stop(true),
            outside_focus: cx.focus_handle().tab_stop(true),
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Open popover -> focuses content root.
        let trigger = cx.debug_bounds("tab-trigger").unwrap();
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));

        // Moving focus to a control inside the popover keeps it open.
        cx.update(|window, cx| {
            let inside = view.read(cx).inside_focus.clone();
            window.focus(&inside, cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));

        // Pressing Tab moves focus out of the popover and closes it (matching Stable).
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(!view.read_with(&cx, |h, cx| h.popover.read(cx).is_open()));
        assert!(cx.update(|window, cx| !view.read(cx).inside_focus.is_focused(window)));
    }
}
