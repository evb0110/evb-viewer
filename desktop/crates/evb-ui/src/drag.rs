//! A row the pointer carries through its list: where the drag begins, which click it takes with it,
//! how the list scrolls while the row is held near its edge, and the line where it would land. The
//! list keeps its offset and decides where that is.
use crate::theme::Theme;
use gpui::{
    App, AsyncApp, Bounds, Context, DispatchPhase, Div, Entity, MouseMoveEvent, Pixels, Point,
    ScrollHandle, Task, WeakEntity, Window, canvas, div, fill, point, prelude::*, px,
};
use std::time::Duration;

/// How far a press moves before it is a drag.
const START: f32 = 6.;
/// How near the edge of a list the row has to be for the list to scroll.
const EDGE: f32 = 40.;
/// What the list scrolls in one tick at the inner end of that zone, and at the edge itself.
const STEP: [f32; 2] = [6., 20.];
const TICK: Duration = Duration::from_millis(16);
/// How thick the line is that shows where a drop lands.
pub const LINE: f32 = 3.;
/// How much of a row shows while it is carried.
pub const CARRIED: f32 = 0.55;

/// What a movement of the pointer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Nothing,
    Started,
    Carried,
    /// The button came up where nobody heard it.
    Ended,
}

/// The row `K` under the pressed pointer. It is a drag once the pointer has moved far enough.
pub struct RowDrag<K> {
    pressed: Option<(K, Point<Pixels>)>,
    pointer: Option<Point<Pixels>>,
    edge: Option<Task<()>>,
    ended: bool,
}

impl<K> Default for RowDrag<K> {
    fn default() -> Self {
        Self {
            pressed: None,
            pointer: None,
            edge: None,
            ended: false,
        }
    }
}

impl<K> RowDrag<K> {
    pub fn press(&mut self, row: K, at: Point<Pixels>) {
        *self = Self {
            pressed: Some((row, at)),
            ..Self::default()
        };
    }

    pub fn moved(&mut self, event: &MouseMoveEvent) -> Moved {
        if event.dragging() {
            self.carry_to(event.position)
        } else if self.end().is_some() {
            Moved::Ended
        } else {
            Moved::Nothing
        }
    }

    pub fn carry_to(&mut self, pointer: Point<Pixels>) -> Moved {
        let Some((_, start)) = &self.pressed else {
            return Moved::Nothing;
        };
        let way = pointer - *start;
        if self.pointer.is_none() && f32::from(way.x).hypot(f32::from(way.y)) < START {
            return Moved::Nothing;
        }
        match self.pointer.replace(pointer) {
            None => Moved::Started,
            Some(_) => Moved::Carried,
        }
    }

    /// A row is pressed, carried or not yet.
    pub fn held(&self) -> bool {
        self.pressed.is_some()
    }

    /// The row being carried.
    pub fn row(&self) -> Option<&K> {
        let (row, _) = self.pressed.as_ref()?;
        self.pointer.map(|_| row)
    }

    /// Where the pointer carries it.
    pub fn pointer(&self) -> Option<Point<Pixels>> {
        self.pointer
    }

    /// Where a drop would land it in `list`: nowhere while the pointer is beside the list.
    pub fn over(&self, list: Bounds<Pixels>) -> Option<Point<Pixels>> {
        self.pointer.filter(|pointer| list.contains(pointer))
    }

    /// Ends the press: dropped or given up, as the list decides. Answers only if a row was carried.
    pub fn end(&mut self) -> Option<(K, Point<Pixels>)> {
        self.edge = None;
        let pressed = self.pressed.take();
        let pointer = self.pointer.take()?;
        self.ended = true;
        pressed.map(|(row, _)| (row, pointer))
    }

    /// The press that carried a row also ends in a click. True once, for that click.
    pub fn takes_click(&mut self) -> bool {
        std::mem::take(&mut self.ended)
    }

    /// How far `list` scrolls in one tick for the row held here: faster towards its edge.
    pub fn edge_step(&self, list: Bounds<Pixels>) -> f32 {
        let Some(pointer) = self.pointer else {
            return 0.;
        };
        let zone = EDGE.min(f32::from(list.size.height) * 0.4);
        let step = |inside: Pixels| {
            let near = 1. - f32::from(inside) / zone;
            (near > 0.).then(|| STEP[0] + (STEP[1] - STEP[0]) * near.min(1.))
        };
        if zone <= 0. {
            0.
        } else if let Some(up) = step(pointer.y - list.top()) {
            -up
        } else {
            step(list.bottom() - pointer.y).unwrap_or(0.)
        }
    }

    /// Call after each movement. While the row is held near an edge of `list`, `tick` scrolls by
    /// `edge_step` and says whether the list moved: at its end the timer stops.
    pub fn follow_edge<V: 'static>(
        &mut self,
        list: Bounds<Pixels>,
        cx: &mut Context<V>,
        tick: fn(&mut V, &mut Context<V>) -> bool,
    ) {
        if self.edge_step(list) == 0. {
            self.edge = None;
        } else if self.edge.as_ref().is_none_or(Task::is_ready) {
            self.edge = Some(
                cx.spawn(async move |view: WeakEntity<V>, cx: &mut AsyncApp| {
                    loop {
                        cx.background_executor().timer(TICK).await;
                        if !view.update(cx, tick).unwrap_or(false) {
                            break;
                        }
                    }
                }),
            );
        }
    }
}

/// Scrolls `list` down by `step` and says whether it moved.
pub fn scroll_by(list: &ScrollHandle, step: f32) -> bool {
    let at = list.offset();
    let to = (at.y - px(step)).clamp(-list.max_offset().y, px(0.));
    list.set_offset(point(at.x, to));
    (to - at.y).abs() >= px(0.01)
}

/// Tells `view` where the pointer goes, also beside the list, where a carried row lands nowhere.
pub fn pointer<V: 'static>(
    view: Entity<V>,
    moved: fn(&mut V, &MouseMoveEvent, &mut Window, &mut Context<V>),
) -> impl IntoElement {
    let listen = move |_, (), window: &mut Window, _: &mut App| {
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                view.update(cx, |view, cx| moved(view, event, window, cx));
            }
        });
    };
    canvas(|_, _, _| (), listen).absolute().size_0()
}

/// The line between two rows where a drop lands. The list places it.
pub fn line(theme: &Theme) -> Div {
    let line = div().absolute().h(px(LINE)).rounded(px(LINE / 2.));
    line.bg(theme.primary)
}

/// The same line in a list that paints itself.
pub fn paint_line(bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window) {
    window.paint_quad(fill(bounds, theme.primary).corner_radii(px(LINE / 2.)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, size};

    struct List {
        drag: RowDrag<u32>,
        left: u32,
    }

    #[gpui::test]
    fn a_carried_row_scrolls_its_list_faster_at_the_edge_and_stops_at_the_end(
        cx: &mut TestAppContext,
    ) {
        let list = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(500.)));
        let view = cx.new(|_| List {
            drag: RowDrag::default(),
            left: 3,
        });
        let at = |y| point(px(20.), px(y));
        view.update(cx, |view, _| {
            view.drag.press(7, at(300.));
            assert_eq!(view.drag.carry_to(at(305.)), Moved::Nothing);
            assert!(view.drag.held() && view.drag.end().is_none());
            assert!(!view.drag.takes_click(), "a press that went nowhere clicks");
            view.drag.press(7, at(300.));
            assert_eq!(view.drag.carry_to(at(307.)), Moved::Started);
            for (y, step) in [
                (140., 0.),
                (560., 0.),
                (100., -20.),
                (40., -20.),
                (580., 13.),
            ] {
                view.drag.carry_to(at(y));
                assert_eq!(view.drag.edge_step(list), step, "at {y}");
            }
            assert_eq!(view.drag.over(list), Some(at(580.)));
            view.drag.carry_to(at(620.));
            assert_eq!(view.drag.over(list), None, "nothing lands beside the list");
            // Never slower than the page list was before this had one owner.
            view.drag.carry_to(at(560.5));
            assert!(view.drag.edge_step(list) >= 6.);
        });
        let ticks = |cx: &mut TestAppContext| {
            view.update(cx, |view, cx| {
                view.drag.follow_edge(list, cx, |view, _| {
                    view.left = view.left.saturating_sub(1);
                    view.left > 0
                })
            });
            for _ in 0..10 {
                cx.executor().advance_clock(TICK);
                cx.run_until_parked();
            }
            view.read_with(cx, |view, _| view.left)
        };
        assert_eq!(ticks(cx), 0);
        view.update(cx, |view, _| view.left = 30);
        assert_eq!(ticks(cx), 20, "a movement starts a timer that had stopped");
        view.update(cx, |view, _| {
            assert_eq!(view.drag.end(), Some((7, at(560.5))));
            assert!(view.drag.takes_click() && !view.drag.takes_click());
        });
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.left), 20);
    }
}
