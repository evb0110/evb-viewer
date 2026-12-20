use super::{Error, PageBox};
use crate::layout::page_transform;
use serde::{Deserialize, Serialize};

/// A rectangle in marker space: fractions of the page's crop turned by its own rotation.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rect {
    pub(crate) left: f64,
    pub(crate) top: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// A PDF user-space point of `page` in marker space.
pub(crate) fn marker_point(page: PageBox, [x, y]: [f64; 2]) -> [f64; 2] {
    let ([a, b, c, d, e, f], w, h) =
        page_transform(page.view_box, page.user_unit, 1.0, page.rotation);
    [(a * x + c * y + e) / w, (b * x + d * y + f) / h]
}

/// A marker-space point of `page` in PDF user space.
pub(crate) fn pdf_point(page: PageBox, [u, v]: [f64; 2]) -> [f64; 2] {
    let ([a, b, c, d, e, f], w, h) =
        page_transform(page.view_box, page.user_unit, 1.0, page.rotation);
    let det = a * d - b * c;
    let (x, y) = (u * w - e, v * h - f);
    [(d * x - c * y) / det, (a * y - b * x) / det]
}

impl Rect {
    pub(crate) fn from_pdf(page: PageBox, [l, b, r, t]: [f64; 4]) -> Result<Self, Error> {
        markers(page, &[[l, t, r, t, l, b, r, b]]).map(|(bounds, _)| bounds)
    }

    pub(crate) fn valid(&self) -> bool {
        self.width > 0.
            && self.height > 0.
            && self.left >= 0.
            && self.top >= 0.
            && self.left + self.width <= 1.0 + 1e-9
            && self.top + self.height <= 1.0 + 1e-9
    }

    /// The predecessor records fractions of the rotated crop. The engine
    /// writes unrotated PDF coordinates, including a nonzero crop origin.
    pub(crate) fn pdf(self, page: PageBox) -> Result<[f64; 4], String> {
        let ([a, b, c, d, e, f], w, h) =
            page_transform(page.view_box, page.user_unit, 1., page.rotation);
        let det = a * d - b * c;
        if !self.valid() || det == 0. || w <= 0. || h <= 0. {
            return Err("Invalid annotation recovery geometry".into());
        }
        let point = |left: f64, top: f64| {
            let x = left.clamp(0., 1.) * w - e;
            let y = top.clamp(0., 1.) * h - f;
            ((d * x - c * y) / det, (a * y - b * x) / det)
        };
        let (x0, y0) = point(self.left, self.top);
        let (x1, y1) = point(self.left + self.width, self.top + self.height);
        let rect = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
        if !rect.iter().all(|n| n.is_finite()) || rect[0] >= rect[2] || rect[1] >= rect[3] {
            return Err("Empty annotation recovery geometry".into());
        }
        Ok(rect)
    }

    pub(crate) fn contains(&self, [x, y]: [f64; 2]) -> bool {
        x >= self.left
            && x <= self.left + self.width
            && y >= self.top
            && y <= self.top + self.height
    }

    /// The rectangle grown by `by` on every side.
    pub(crate) fn grown(self, by: f64) -> Self {
        Self {
            left: self.left - by,
            top: self.top - by,
            width: self.width + 2. * by,
            height: self.height + 2. * by,
        }
    }

    pub(crate) fn translated(self, dx: f64, dy: f64) -> Self {
        Self {
            left: self.left + dx,
            top: self.top + dy,
            ..self
        }
    }

    pub(crate) fn union(self, other: Self) -> Self {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        Self {
            left,
            top,
            width: (self.left + self.width).max(other.left + other.width) - left,
            height: (self.top + self.height).max(other.top + other.height) - top,
        }
    }
}

pub(crate) fn markers(page: PageBox, quads: &[[f64; 8]]) -> Result<(Rect, Vec<Rect>), Error> {
    let ([a, b, c, d, e, f], w, h) =
        page_transform(page.view_box, page.user_unit, 1.0, page.rotation);
    let point = |x, y| ((a * x + c * y + e) / w, (b * x + d * y + f) / h);
    let mut lines = Vec::new();
    for &[x0, y0, x1, y1, x2, y2, x3, y3] in quads {
        // SaveMutations takes rectangles in the turned crop box. A skewed
        // quad cannot round-trip through that representation.
        if !(x0 < x1 && y0 > y2 && x0 == x2 && x1 == x3 && y0 == y1 && y2 == y3) {
            return Err(Error::new(
                "selection",
                "Highlight requires rectangular PDF quads",
            ));
        }
        let (x, y) = point(x0, y0);
        let (u, v) = point(x3, y3);
        if ![x, y, u, v].iter().all(|n| (0.0..=1.0).contains(n)) {
            return Err(Error::new("selection", "Highlight outside the page"));
        }
        lines.push(Rect {
            left: x.min(u),
            top: y.min(v),
            width: (u - x).abs(),
            height: (v - y).abs(),
        });
    }
    let bounds = lines
        .iter()
        .copied()
        .reduce(Rect::union)
        .ok_or_else(|| Error::new("selection", "Select text to highlight"))?;
    Ok((bounds, lines))
}
