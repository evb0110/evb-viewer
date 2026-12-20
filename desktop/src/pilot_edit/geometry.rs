use super::{Error, PageBox};
use crate::layout::page_transform;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rect {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Rect {
    pub(super) fn from_pdf(page: PageBox, [l, b, r, t]: [f64; 4]) -> Result<Self, Error> {
        markers(page, &[[l, t, r, t, l, b, r, b]]).map(|(bounds, _)| bounds)
    }

    pub(super) fn valid(&self) -> bool {
        self.width > 0.
            && self.height > 0.
            && self.left >= 0.
            && self.top >= 0.
            && self.left + self.width <= 1.0 + 1e-9
            && self.top + self.height <= 1.0 + 1e-9
    }

    /// The predecessor records fractions of the rotated crop. The engine
    /// writes unrotated PDF coordinates, including a nonzero crop origin.
    pub(super) fn pdf(self, page: PageBox) -> Result<[f64; 4], String> {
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

    pub(super) fn union(self, other: Self) -> Self {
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

pub(super) fn markers(page: PageBox, quads: &[[f64; 8]]) -> Result<(Rect, Vec<Rect>), Error> {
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
