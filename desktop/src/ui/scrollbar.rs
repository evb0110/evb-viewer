//! A track in window coordinates and a position in content coordinates.
//! Keep the latter in f64 even when one pixel of travel spans thousands of rows.
use gpui::{
    Along, App, Axis, Bounds, DispatchPhase, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Styled, Window, canvas, fill,
    point, px, size,
};
use gpui_component::{ActiveTheme as _, Theme};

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

    #[cfg(test)]
    pub fn range(self) -> f64 {
        self.range
    }

    #[cfg(test)]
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

    pub fn paint(self, held: bool, window: &mut Window, cx: &App) {
        let (track, thumb) = self.quads(held, cx.theme(), window.scale_factor());
        window.paint_quad(track);
        window.paint_quad(thumb);
    }

    fn quads(self, held: bool, theme: &Theme, scale: f32) -> (gpui::PaintQuad, gpui::PaintQuad) {
        let mut thumb = self.thumb();
        thumb.origin = thumb
            .origin
            .apply_along(self.axis, |v| (v * scale).round() / scale);
        let color = if held {
            theme.primary
        } else {
            theme.scrollbar_thumb
        };
        (
            fill(self.track, theme.background.opacity(0.68)),
            fill(thumb, color).corner_radii(px(WIDTH / 2. - INSET)),
        )
    }
}

/// A sibling after a tracked scrollport. It takes no layout space and only
/// occludes the track while there is something to scroll.
#[track_caller]
pub fn overlay(handle: &gpui::ScrollHandle) -> impl IntoElement + use<> {
    let id = gpui::ElementId::CodeLocation(*std::panic::Location::caller());
    let handle = handle.clone();
    canvas(
        move |_, window, _| {
            let bar = Scrollbar::vertical(
                handle.bounds(),
                handle.max_offset().y.into(),
                -f64::from(handle.offset().y),
            )?;
            let hit = window.insert_hitbox(bar.track, HitboxBehavior::BlockMouseExceptScroll);
            Some((bar, hit, handle))
        },
        move |_, state, window, cx| {
            let Some((bar, hit, handle)) = state else {
                return;
            };
            let grip = window.use_keyed_state(id, cx, |_, _| std::cell::Cell::new(None));
            bar.paint(grip.read(cx).get().is_some(), window, cx);
            let set = move |to: f64| handle.set_offset(point(handle.offset().x, px(-to as f32)));
            let down = grip.clone();
            let page = set.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hit.is_hovered(window)
                {
                    match bar.press(event.position) {
                        Press::Thumb(at) => down.read(cx).set(Some(at)),
                        Press::Page(to) => page(to),
                    }
                    cx.stop_propagation();
                    window.refresh();
                }
            });
            let held = grip.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && let Some(at) = held.read(cx).get()
                {
                    if event.dragging() {
                        set(bar.drag(event.position, at));
                    } else {
                        held.read(cx).set(None);
                    }
                    window.refresh();
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && grip.read(cx).take().is_some()
                {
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
