//! The edge between two panels that the user drags. The panel's owner keeps the width and the
//! drag's start; the grip and the way a drag is followed are the same everywhere.
use gpui::{
    App, Axis, CursorStyle, DispatchPhase, Div, ElementId, Hsla, IntoElement, MouseButton,
    MouseMoveEvent, MouseUpEvent, Role, Stateful, Window, canvas, div, prelude::*, px,
};
use std::rc::Rc;

const GROUP: &str = "sash";

/// A grip over the `gap` two panels leave between them. It reaches past the gap on both sides, so
/// it is easy to catch, without taking room from either panel. Draw it after both of them.
pub struct Sash {
    /// Whether the panels stand side by side or one above the other.
    pub axis: Axis,
    /// Where the gap starts in the grip's positioned parent.
    pub at: f32,
    pub gap: f32,
    /// How far the grip reaches over the panel before and after the gap.
    pub reach: [f32; 2],
    /// The thickness of the line in the middle of the gap.
    pub line: f32,
    pub rest: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub dragging: bool,
}

impl Sash {
    /// The reach beside a document or list, whose scrollbar stands at that edge, and elsewhere.
    pub const BESIDE_SCROLLBAR: f32 = 3.0;
    pub const REACH: f32 = 6.0;

    pub fn grip(self, id: impl Into<ElementId>) -> Stateful<Div> {
        let [before, after] = self.reach;
        let start = px(self.at - before);
        let thickness = px(before + self.gap + after);
        let inset = px(before + (self.gap - self.line) * 0.5);
        let side_by_side = self.axis == Axis::Horizontal;
        let (rest, hover) = if self.dragging {
            (self.active, self.active)
        } else {
            (self.rest, self.hover)
        };
        let line = div()
            .absolute()
            .bg(rest)
            .group_hover(GROUP, move |style| style.bg(hover));
        div()
            .id(id)
            .group(GROUP)
            .role(Role::Splitter)
            .absolute()
            .block_mouse_except_scroll()
            .cursor(cursor(self.axis))
            .map(|grip| {
                if side_by_side {
                    grip.top_0().h_full().left(start).w(thickness)
                } else {
                    grip.left_0().w_full().top(start).h(thickness)
                }
            })
            .child(if side_by_side {
                line.top_0().h_full().left(inset).w(px(self.line))
            } else {
                line.left_0().w_full().top(inset).h(px(self.line))
            })
    }
}

fn cursor(axis: Axis) -> CursorStyle {
    match axis {
        Axis::Horizontal => CursorStyle::ResizeColumn,
        Axis::Vertical => CursorStyle::ResizeRow,
    }
}

/// Follows a drag that has started, wherever in the window the pointer goes. Render it only while
/// the drag lasts. A release outside the window may never arrive, so the first move without the
/// button ends the drag too.
pub fn follow_drag(
    axis: Axis,
    moved: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ended: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let ended = Rc::new(ended);
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            window.set_window_cursor_style(cursor(axis));
            let released = ended.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                } else if event.dragging() {
                    moved(event, window, cx);
                } else {
                    ended(&(), window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    released(&(), window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Modifiers, MouseDownEvent, Render, TestAppContext, point};

    /// A panel docked on the right of a page that takes the mouse for itself.
    struct Panels {
        width: f32,
        drag: Option<(f32, f32)>,
    }

    impl Render for Panels {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let sash = Sash {
                axis: Axis::Horizontal,
                at: 0.0,
                gap: 4.0,
                reach: [Sash::BESIDE_SCROLLBAR, Sash::REACH],
                line: 4.0,
                rest: gpui::black(),
                hover: gpui::black(),
                active: gpui::black(),
                dragging: self.drag.is_some(),
            };
            div()
                .size_full()
                .flex()
                .child(div().id("page").flex_1().h_full().occlude())
                .child(
                    div()
                        .relative()
                        .flex()
                        .h_full()
                        .child(div().w(px(4.0)))
                        .child(div().id("panel").w(px(self.width)).h_full().occlude())
                        .child(sash.grip("grip").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|panels, event: &MouseDownEvent, _, cx| {
                                panels.drag = Some((f32::from(event.position.x), panels.width));
                                cx.notify();
                            }),
                        )),
                )
                .when(self.drag.is_some(), |root| {
                    root.child(follow_drag(
                        Axis::Horizontal,
                        cx.listener(|panels, event: &MouseMoveEvent, _, cx| {
                            let (start, width) = panels.drag.unwrap();
                            panels.width = width + start - f32::from(event.position.x);
                            cx.notify();
                        }),
                        cx.listener(|panels, _: &(), _, cx| {
                            panels.drag = None;
                            cx.notify();
                        }),
                    ))
                })
        }
    }

    #[gpui::test]
    fn a_grip_is_caught_beside_its_line_and_followed_over_both_panels(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Panels {
            width: 300.0,
            drag: None,
        });
        cx.simulate_resize(gpui::size(px(1000.0), px(600.0)));
        let state = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |panels, _| (panels.width, panels.drag.is_some()))
        };
        let left = Some(MouseButton::Left);
        let none = Modifiers::none();
        // The gap runs from 696 to 700.
        for (x, caught) in [(690.0, false), (694.0, true), (705.0, true), (708.0, false)] {
            let at = point(px(x), px(300.0));
            cx.simulate_mouse_down(at, MouseButton::Left, none);
            assert_eq!(state(cx).1, caught, "{x}");
            cx.simulate_mouse_up(at, MouseButton::Left, none);
            assert_eq!(state(cx), (300.0, false), "{x}");
        }

        // Over the page it grows, back over the panel it shrinks.
        cx.simulate_mouse_down(point(px(698.0), px(300.0)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(500.0), px(300.0)), left, none);
        assert_eq!(state(cx), (498.0, true));
        cx.simulate_mouse_move(point(px(800.0), px(300.0)), left, none);
        assert_eq!(state(cx), (198.0, true));
        cx.simulate_mouse_move(point(px(400.0), px(300.0)), left, none);
        cx.simulate_mouse_up(point(px(400.0), px(300.0)), MouseButton::Left, none);
        assert_eq!(state(cx), (598.0, false));

        // A release nobody saw ends the drag where it was.
        cx.simulate_mouse_down(point(px(400.0), px(300.0)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(px(450.0), px(300.0)), left, none);
        cx.simulate_mouse_move(point(px(300.0), px(300.0)), None, none);
        assert_eq!(state(cx), (548.0, false));
    }
}
