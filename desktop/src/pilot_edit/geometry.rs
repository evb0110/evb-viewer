use super::{Error, PageBox};
use crate::layout::page_transform;
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
pub(super) struct Rect {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Rect {
    fn union(self, other: Self) -> Self {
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
