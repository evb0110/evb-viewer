#![allow(dead_code)] // Shared UI primitive for Tracks D, H, J, and K.
//! Anchored floating popover: Stable's `AppPopover`.
//!
//! Built on GPUI's `deferred(anchored().snap_to_window_with_margin(..))` at the
//! standard floating layer priority (`100`), matching `ui::Menu` and `ui::Select`.
//! Saves focus on open, restores trigger focus on Escape or `close(true, ..)`,
//! dismisses on outside click without double-toggling clicks on the trigger,
//! and suppresses active tooltips while open.

use super::{
    tokens::{self, RADIUS_MD, SPACE_3XL},
    tooltip::dismiss_active_tooltips,
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, BoxShadow, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Pixels, Point, RenderOnce, Role, SharedString, StatefulInteractiveElement,
    Styled, Window, anchored, canvas, deferred, div, point, px, rgba,
};
use std::{cell::Cell, rc::Rc};

const POPOVER_PRIORITY: usize = 100;
const POPOVER_MARGIN: f32 = 8.0;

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
        dismiss_active_tooltips(cx);
        window.focus(&self.content_focus, cx);
        cx.notify();
    }

    pub fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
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
        content: content.into_any_element(),
        side: PopoverSide::Bottom,
        align: PopoverAlign::Start,
        offset: px(SPACE_3XL),
        role: Role::Dialog,
        disabled: false,
    }
}

/// Builder element returned by [`popover`].
#[derive(IntoElement)]
pub struct PopoverElement {
    entity: Entity<Popover>,
    id: ElementId,
    label: SharedString,
    trigger: AnyElement,
    content: AnyElement,
    side: PopoverSide,
    align: PopoverAlign,
    offset: Pixels,
    role: Role,
    disabled: bool,
}

impl PopoverElement {
    pub fn side(mut self, side: PopoverSide) -> Self {
        self.side = side;
        self
    }

    pub fn align(mut self, align: PopoverAlign) -> Self {
        self.align = align;
        self
    }

    pub fn offset(mut self, offset: Pixels) -> Self {
        self.offset = offset;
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
        (PopoverSide::Left, PopoverAlign::Center) => {
            (point(trigger.origin.x - offset, center_y), Anchor::TopRight)
        }
        (PopoverSide::Left, PopoverAlign::End) => (
            point(trigger.origin.x - offset, trigger.bottom()),
            Anchor::BottomRight,
        ),
        (PopoverSide::Right, PopoverAlign::Start) => (
            point(trigger.right() + offset, trigger.origin.y),
            Anchor::TopLeft,
        ),
        (PopoverSide::Right, PopoverAlign::Center) => {
            (point(trigger.right() + offset, center_y), Anchor::TopLeft)
        }
        (PopoverSide::Right, PopoverAlign::End) => (
            point(trigger.right() + offset, trigger.bottom()),
            Anchor::BottomLeft,
        ),
    }
}

impl RenderOnce for PopoverElement {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let dark = cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark);
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };

        let read = self.entity.read(cx);
        let is_open = read.open && !self.disabled;
        let content_focus = read.content_focus.clone();
        let trigger_bounds_cell = read.trigger_bounds.clone();
        let trigger_bounds = trigger_bounds_cell.get();
        let probe_bounds = trigger_bounds_cell.clone();

        let mut wrapper = div()
            .id(self.id.clone())
            .relative()
            .child(self.trigger)
            .child(
                canvas(
                    move |bounds, _, _| probe_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        if is_open {
            let (anchor_pos, anchor_corner) =
                anchor_position_and_corner(trigger_bounds, self.side, self.align, self.offset);
            let dismiss_entity = self.entity.clone();
            let dismiss_bounds = trigger_bounds_cell.clone();
            let key_entity = self.entity.clone();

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
                .rounded(px(RADIUS_MD))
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
                    }
                })
                .child(self.content);

            wrapper = wrapper.child(
                deferred(
                    anchored()
                        .position(anchor_pos)
                        .anchor(anchor_corner)
                        .snap_to_window_with_margin(px(POPOVER_MARGIN))
                        .child(surface),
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
}
