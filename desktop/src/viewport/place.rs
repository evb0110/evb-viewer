//! The way to a part of a page, such as the annotation of a pressed row.
use super::Viewer;
use crate::{
    layout::{Geometry, Rect},
    pilot_edit::geometry,
};

/// A zero-based page, and the part of it unless it is the whole page.
pub(super) struct Place {
    pub(super) page: u32,
    pub(super) bounds: Option<geometry::Rect>,
}

/// This much of a place, or of the view for one larger than it, counts as seen.
const SEEN: f64 = 1.0 / 3.0;

impl Viewer {
    pub(super) fn focus_place(&mut self, place: &Place, cx: &gpui::App) {
        let page = place.page as usize + 1;
        if let Some(g) = &self.geometry
            && self.sees(g, place)
        {
            self.wheel.fence(&mut self.scroll);
            self.clear_quiet();
            self.land(page, |_| {});
            return;
        }
        if let Some(part) = self.turned(place) {
            self.explicit_anchor(
                self.destination_anchor(page, part.top, 0.3),
                Some([part.left, part.left + part.width]),
                cx,
            );
        } else {
            self.explicit_jump(page, cx);
        }
    }

    /// The part of the page as the view shows it, turned with the view.
    fn turned(&self, place: &Place) -> Option<Rect> {
        let part = place.bounds?;
        let (right, bottom) = (1.0 - part.left - part.width, 1.0 - part.top - part.height);
        let (left, top) = match self.rotation {
            90 => (bottom, part.left),
            180 => (right, bottom),
            270 => (part.top, right),
            _ => (part.left, part.top),
        };
        let (mut width, mut height) = (part.width, part.height);
        if !self.rotation.is_multiple_of(180) {
            std::mem::swap(&mut width, &mut height);
        }
        Some(Rect {
            left,
            top,
            width,
            height,
        })
    }

    /// Where the place lies in the scrolled content, if its page is laid out.
    fn placed(&self, geometry: &Geometry, place: &Place) -> Option<Rect> {
        let page = place.page as usize + 1;
        let (first, last) = self.row();
        if !self.continuous && !(first..=last).contains(&page) {
            return None;
        }
        let sheet = *geometry.page_rects.get(self.geometry_page(page) - 1)?;
        let sheet = Rect {
            top: sheet.top - geometry.physical_scroll_origin,
            ..sheet
        };
        let full = self.sheet_rect(page, sheet);
        Some(self.turned(place).map_or(sheet, |part| Rect {
            left: full.left + part.left * full.width,
            top: full.top + part.top * full.height,
            width: part.width * full.width,
            height: part.height * full.height,
        }))
    }

    fn sees(&self, geometry: &Geometry, place: &Place) -> bool {
        // A flat line has no height, and still lies inside or outside.
        let seen = |start: f64, length: f64, from: f64, view: f64| {
            (start + length).min(from + view) - start.max(from) >= length.min(view) * SEEN
        };
        self.placed(geometry, place).is_some_and(|rect| {
            seen(rect.top, rect.height, self.scroll.top, self.viewport.1)
                && seen(rect.left, rect.width, self.scroll.left, self.viewport.0)
        })
    }
}
