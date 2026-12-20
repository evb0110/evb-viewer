//! The vertical scrollbar overlays the page gutter. Its track covers the
//! entire document, including rows beyond the browser's physical scroll limit.
use super::{Drag, Viewer};
use crate::shell::theme::Theme;
use gpui::{Bounds, Pixels, Point, Window, fill, point, px, size};

const WIDTH: f32 = 14.0;
const MIN_THUMB: f64 = 24.0;

struct Bar {
    viewport: f64,
    range: f64,
    top: f64,
    length: f64,
}

impl Bar {
    fn new(viewport: f64, content: f64, scroll: f64) -> Option<Self> {
        if content <= viewport || viewport <= MIN_THUMB {
            return None;
        }
        let range = content - viewport;
        let length = (viewport * viewport / content).max(MIN_THUMB);
        let top = (viewport - length) * (scroll / range).clamp(0.0, 1.0);
        Some(Self {
            viewport,
            range,
            top,
            length,
        })
    }

    /// Keep the point the user grabbed under the pointer, even on a long
    /// document where the minimum thumb length dominates the ratio.
    fn scroll_at(&self, y: f64, grab: f64) -> f64 {
        ((y - grab) / (self.viewport - self.length)).clamp(0.0, 1.0) * self.range
    }

    fn page_delta(&self, y: f64) -> f64 {
        if y < self.top {
            -self.viewport
        } else if y >= self.top + self.length {
            self.viewport
        } else {
            0.0
        }
    }
}

impl Viewer {
    fn scrollbar(&self) -> Option<Bar> {
        let g = self.geometry.as_ref()?;
        Bar::new(g.viewport_height, g.content_height, self.scroll.top)
    }

    pub(super) fn scrollbar_down(&mut self, position: Point<Pixels>) -> bool {
        if f32::from(position.x) < self.origin.0 + self.viewport.0 as f32 - WIDTH {
            return false;
        }
        let Some(bar) = self.scrollbar() else {
            return false;
        };
        let y = f64::from(f32::from(position.y) - self.origin.1);
        let delta = bar.page_delta(y);
        if delta == 0.0 {
            self.drag = Some(Drag::Thumb(y - bar.top));
        } else {
            self.scroll_by(0.0, delta);
        }
        true
    }

    pub(super) fn drag_thumb(&mut self, y: Pixels, grab: f64) {
        if let Some(bar) = self.scrollbar() {
            let top = bar.scroll_at(f64::from(f32::from(y) - self.origin.1), grab);
            self.scroll_by(0.0, top - self.scroll.top);
        }
    }

    pub(super) fn paint_scrollbar(
        &self,
        bounds: Bounds<Pixels>,
        theme: Theme,
        window: &mut Window,
    ) {
        let Some(bar) = self.scrollbar() else { return };
        let origin = point(bounds.right() - px(WIDTH), bounds.top());
        let track = Bounds::new(origin, size(px(WIDTH), bounds.size.height));
        let thumb = Bounds::new(
            origin + point(px(3.0), px(bar.top as f32)),
            size(px(WIDTH - 6.0), px(bar.length as f32)),
        );
        let color = if matches!(self.drag, Some(Drag::Thumb(_))) {
            theme.primary
        } else {
            theme.muted.opacity(0.65)
        };
        window.paint_quad(fill(track, theme.chrome.opacity(0.68)));
        window.paint_quad(fill(thumb, color).corner_radii(px(4.0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_covers_the_visible_fraction_and_track_clicks_page() {
        assert!(Bar::new(800.0, 800.0, 0.0).is_none());
        let bar = Bar::new(800.0, 3200.0, 800.0).unwrap();
        assert_eq!((bar.top, bar.length), (200.0, 200.0));
        assert_eq!(bar.page_delta(199.0), -800.0);
        assert_eq!(bar.page_delta(200.0), 0.0);
        assert_eq!(bar.page_delta(399.0), 0.0);
        assert_eq!(bar.page_delta(400.0), 800.0);
    }

    #[test]
    fn minimum_thumb_traverses_all_21601_pages_without_a_jump_on_grab() {
        let height = 826.0;
        let content = 21601.0 * 1680.0;
        let middle = (content - height) / 2.0;
        let bar = Bar::new(height, content, middle).unwrap();
        assert_eq!(bar.length, MIN_THUMB);
        let grab = 7.0;
        assert_eq!(bar.scroll_at(bar.top + grab, grab), middle);
        assert_eq!(bar.scroll_at(height, grab), content - height);
        assert_eq!(bar.scroll_at(0.0, grab), 0.0);
    }
}
