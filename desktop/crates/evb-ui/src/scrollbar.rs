//! A track in window coordinates and a position in content coordinates.
//! Keep the latter in f64 even when one pixel of travel spans thousands of rows.
use crate::theme::Theme;
use gpui::{
    Along, App, Axis, Bounds, DispatchPhase, Div, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, RenderOnce,
    ScrollHandle, Stateful, StatefulInteractiveElement, Styled, Window, canvas, fill, point, px,
    size,
};
use gpui_base::ScrollbarHandle;

const WIDTH: f32 = 14.;
const INSET: f32 = 3.;
const MIN_THUMB: f64 = 24.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grip(f64);

pub enum Press {
    Thumb(Grip),
    Page(f64),
}

#[derive(Clone, Copy)]
pub struct Scrollbar {
    axis: Axis,
    track: Bounds<Pixels>,
    view: f64,
    range: f64,
    offset: f64,
    top: f64,
    length: f64,
}

impl Scrollbar {
    pub const fn width() -> f32 {
        WIDTH
    }

    pub fn vertical(area: Bounds<Pixels>, range: f64, offset: f64) -> Option<Self> {
        Self::new(Axis::Vertical, area, range, offset, false)
    }

    // Check the edge before asking a document for the extent of its visible rows.
    pub fn at(
        area: Bounds<Pixels>,
        pointer: Point<Pixels>,
        bar: impl Fn(Axis) -> Option<Self>,
    ) -> Option<(Axis, Self)> {
        [Axis::Vertical, Axis::Horizontal]
            .into_iter()
            .find_map(|axis| {
                let edge = (area.bottom_right() - pointer).along(axis.invert());
                if edge > px(WIDTH) {
                    return None;
                }
                let bar = bar(axis)?;
                bar.hit(pointer).then_some((axis, bar))
            })
    }

    pub fn new(
        axis: Axis,
        area: Bounds<Pixels>,
        range: f64,
        offset: f64,
        corner: bool,
    ) -> Option<Self> {
        let view = f64::from(area.size.along(axis));
        let width = px(WIDTH);
        let track = match axis {
            Axis::Vertical => Bounds::new(
                point(area.right() - width, area.top()),
                size(width, area.size.height),
            ),
            Axis::Horizontal => {
                let span = area.size.width - if corner { width } else { px(0.) };
                Bounds::new(point(area.left(), area.bottom() - width), size(span, width))
            }
        };
        let span = f64::from(track.size.along(axis));
        if range <= 0. || span <= MIN_THUMB {
            return None;
        }
        let length = (span * view / (view + range)).max(MIN_THUMB);
        let top = (span - length) * (offset / range).clamp(0., 1.);
        Some(Self {
            axis,
            track,
            view,
            range,
            offset,
            top,
            length,
        })
    }

    pub fn offset(self) -> f64 {
        self.offset
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn range(self) -> f64 {
        self.range
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn track(self) -> Bounds<Pixels> {
        self.track
    }

    pub fn hit(self, pointer: Point<Pixels>) -> bool {
        self.track.contains(&pointer)
    }

    fn along(self, pointer: Point<Pixels>) -> f64 {
        f64::from((pointer - self.track.origin).along(self.axis))
    }

    pub fn press(self, pointer: Point<Pixels>) -> Press {
        let grab = self.along(pointer) - self.top;
        if (0.0..self.length).contains(&grab) {
            return Press::Thumb(Grip(grab));
        }
        Press::Page((self.offset + self.view.copysign(grab)).clamp(0., self.range))
    }

    pub fn drag(self, pointer: Point<Pixels>, grip: Grip) -> f64 {
        let travel = f64::from(self.track.size.along(self.axis)) - self.length;
        ((self.along(pointer) - grip.0) / travel).clamp(0., 1.) * self.range
    }

    pub fn thumb(self) -> Bounds<Pixels> {
        let origin = self
            .track
            .origin
            .apply_along(self.axis, |v| v + px(self.top as f32))
            .apply_along(self.axis.invert(), |v| v + px(INSET));
        let size = self
            .track
            .size
            .apply_along(self.axis, |_| px(self.length as f32))
            .apply_along(self.axis.invert(), |v| v - px(2. * INSET));
        Bounds::new(origin, size)
    }

    pub fn paint(self, held: bool, theme: &Theme, scale: f32, window: &mut Window) {
        let mut thumb = self.thumb();
        thumb.origin = thumb
            .origin
            .apply_along(self.axis, |v| (v * scale).round() / scale);
        let color = if held {
            theme.primary
        } else {
            theme.scrollbar_thumb
        };
        window.paint_quad(fill(self.track, theme.chrome.opacity(0.68)));
        window.paint_quad(fill(thumb, color).corner_radii(px(WIDTH / 2. - INSET)));
    }
}

/// For an ordinary column without an external scroll position.
#[derive(IntoElement)]
pub struct ScrollArea(Stateful<Div>, Axis);

pub fn scroll_y(body: Stateful<Div>) -> ScrollArea {
    ScrollArea(body, Axis::Vertical)
}

pub fn scroll_x(body: Stateful<Div>) -> ScrollArea {
    ScrollArea(body, Axis::Horizontal)
}

impl RenderOnce for ScrollArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = gpui::Element::id(&self.0).unwrap();
        let scroll = window.use_keyed_state((id, "scroll"), cx, |_, _| ScrollHandle::new());
        let handle = scroll.read(cx);
        match self.1 {
            Axis::Vertical => scroll_area(self.0, handle),
            Axis::Horizontal => self
                .0
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(handle)
                .child(gpui_base::ScrollableMask::vertical_wheel(handle))
                .child(overlay(handle, Axis::Horizontal)),
        }
    }
}

/// Bind the finished column so the overlay comes after all indexed rows.
pub fn scroll_area(body: Stateful<Div>, handle: &ScrollHandle) -> Stateful<Div> {
    body.overflow_y_scroll()
        .track_scroll(handle)
        .child(list_bar(handle))
}

/// Virtual lists already own their scrollport. Mount the overlay after the list.
#[track_caller]
pub fn list_bar<H: ScrollbarHandle + Clone>(handle: &H) -> impl IntoElement + use<H> {
    overlay(handle, Axis::Vertical)
}

// ListState freezes its estimated total height for a drag, until release or unmount.
struct Drag<H: ScrollbarHandle> {
    handle: H,
    at: Grip,
    _activation: gpui::Subscription,
}
impl<H: ScrollbarHandle> Drop for Drag<H> {
    fn drop(&mut self) {
        self.handle.end_drag();
    }
}

#[track_caller]
pub fn overlay<H: ScrollbarHandle + Clone>(handle: &H, axis: Axis) -> impl IntoElement + use<H> {
    let id = gpui::ElementId::CodeLocation(*std::panic::Location::caller());
    let handle = handle.clone();
    canvas(
        move |_, window, _| {
            let area = handle.viewport_bounds();
            let range = (handle.content_size() - area.size).along(axis);
            let bar = Scrollbar::new(
                axis,
                area,
                range.into(),
                -f64::from(handle.offset().along(axis)),
                false,
            )?;
            // As on a painted list, only a press on the bar can take a drag.
            // A blocking hitbox would hide rows during a drag started elsewhere.
            let hit = window.insert_hitbox(bar.track, HitboxBehavior::Normal);
            Some((bar, hit, handle))
        },
        move |_, state, window, cx| {
            let Some((bar, hit, handle)) = state else {
                return;
            };
            // GPUI scopes this key by the enclosing list's element id.
            let grip = window.use_keyed_state(id, cx, |_, _| None::<Drag<H>>);
            let held = grip.read(cx).is_some();
            bar.paint(
                held,
                &crate::Look::of(cx).theme(),
                window.scale_factor(),
                window,
            );
            let set = move |h: &H, to: f64| {
                h.set_offset(h.offset().apply_along(axis, |_| px(-to as f32)))
            };
            let down = grip.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hit.is_hovered(window)
                    && !cx.has_active_drag()
                {
                    match bar.press(event.position) {
                        Press::Thumb(at) => down.update(cx, |drag, cx| {
                            handle.start_drag();
                            *drag = Some(Drag {
                                handle: handle.clone(),
                                at,
                                _activation: cx.observe_window_activation(window, |drag, w, _| {
                                    if !w.is_window_active() {
                                        drag.take();
                                    }
                                }),
                            });
                        }),
                        Press::Page(to) => set(&handle, to),
                    }
                    cx.stop_propagation();
                    window.refresh();
                }
            });
            let held = grip.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let Some(drag) = held.read(cx) else { return };
                if event.dragging() {
                    set(&drag.handle, bar.drag(event.position, drag.at));
                } else {
                    held.update(cx, |drag, _| *drag = None);
                }
                window.refresh();
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && grip.read(cx).is_some()
                {
                    grip.update(cx, |drag, _| *drag = None);
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        },
    )
    .absolute()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_covers_the_visible_fraction_and_track_clicks_page() {
        let area = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(800.)));
        let at = |y| point(px(395.), px(y));
        assert!(Scrollbar::vertical(area, 0., 0.).is_none());
        let bar = Scrollbar::vertical(area, 2400., 800.).unwrap();
        assert_eq!(
            (bar.thumb().top(), bar.thumb().size.height),
            (px(200.), px(200.))
        );
        assert!(matches!(bar.press(at(199.)), Press::Page(0.)));
        assert!(matches!(bar.press(at(200.)), Press::Thumb(_)));
        assert!(matches!(bar.press(at(399.)), Press::Thumb(_)));
        assert!(matches!(bar.press(at(400.)), Press::Page(1600.)));
    }

    #[test]
    fn minimum_thumb_traverses_all_21601_pages_without_a_jump_on_grab() {
        let area = Bounds::new(point(px(80.), px(31.)), size(px(400.), px(826.)));
        let range = 21601. * 1680. - 826.;
        let middle = range / 2. + 0.25;
        let bar = Scrollbar::vertical(area, range, middle).unwrap();
        assert_eq!(bar.thumb().size.height, px(24.));
        let grab = bar.thumb().origin + point(px(2.), px(7.));
        let Press::Thumb(grip) = bar.press(grab) else {
            panic!("expected a thumb drag")
        };
        assert_eq!(bar.drag(grab, grip), middle);
        assert_eq!(bar.drag(area.bottom_right(), grip), range);
        assert_eq!(bar.drag(area.origin, grip), 0.);
        assert!(
            Scrollbar::vertical(Bounds::new(area.origin, size(px(400.), px(24.))), range, 0.)
                .is_none()
        );
    }
}
