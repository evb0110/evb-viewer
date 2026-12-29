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

/// The page on which a label appears upright. The stored turn is relative to
/// the page's own /Rotate, so undo just the label's turn.
pub(crate) fn label_page(page: PageBox, rotation: u16) -> PageBox {
    PageBox {
        rotation: (page.rotation + 360 - rotation % 360) % 360,
        ..page
    }
}

impl Rect {
    /// Grow in the label's upright frame, shifting up only at the bottom
    /// edge. The field and the PDF shaper each supply their own line count.
    pub(crate) fn fit_label_height(mut self, lines: usize, em_y: f64) -> Self {
        self.height = (super::label_height(lines) * em_y).max(self.height).min(1.);
        self.top = self.top.min(1. - self.height);
        self
    }

    /// FreeText stores the layout box before rotation around its centre.
    /// Change the coordinate frame of the centre, keeping the wrap width
    /// and line height in page units (unrotateAnnotationPlacementRect).
    pub(crate) fn label_in(self, from: PageBox, to: PageBox) -> Self {
        if from.rotation == to.rotation {
            return self;
        }
        let centre = [self.left + self.width / 2., self.top + self.height / 2.];
        let [x, y] = marker_point(to, pdf_point(from, centre));
        let (w, h) = from.turned_size(0);
        let (tw, th) = to.turned_size(0);
        let width = self.width * w / tw;
        let height = self.height * h / th;
        Self {
            left: x - width / 2.,
            top: y - height / 2.,
            width,
            height,
        }
    }

    pub(crate) fn from_pdf(page: PageBox, [l, b, r, t]: [f64; 4]) -> Result<Self, Error> {
        if !(l < r && b < t) || ![l, b, r, t].iter().all(|n| n.is_finite()) {
            return Err(Error::new(
                "selection",
                "Highlight requires rectangular PDF quads",
            ));
        }
        let ([a, b_m, c, d, e, f], w, h) =
            page_transform(page.view_box, page.user_unit, 1.0, page.rotation);
        let point = |x, y| ((a * x + c * y + e) / w, (b_m * x + d * y + f) / h);
        let (x, y) = point(l, t);
        let (u, v) = point(r, b);
        if ![x, y, u, v].iter().all(|n| (0.0..=1.0).contains(n)) {
            return Err(Error::new("selection", "Highlight outside the page"));
        }
        Ok(Self {
            left: x.min(u),
            top: y.min(v),
            width: (u - x).abs(),
            height: (v - y).abs(),
        })
    }

    pub(crate) fn valid(&self) -> bool {
        self.width > 0.
            && self.height > 0.
            && self.left >= 0.
            && self.top >= 0.
            && self.left + self.width <= 1.0 + 1e-9
            && self.top + self.height <= 1.0 + 1e-9
    }

    /// A quarter-turned FreeText annotation can fit near a page edge even
    /// when the pre-rotation layout rectangle extends beyond that edge.
    pub(crate) fn valid_label(self, page: PageBox, rotation: u16) -> bool {
        self.valid()
            || (matches!(rotation, 90 | 270)
                && self.label_in(page, label_page(page, rotation)).valid())
    }

    /// The predecessor records fractions of the rotated crop. The engine
    /// writes unrotated PDF coordinates, including a nonzero crop origin.
    pub(crate) fn pdf(self, page: PageBox) -> Result<[f64; 4], String> {
        self.label_pdf(page, 0)
    }

    pub(crate) fn label_pdf(self, page: PageBox, rotation: u16) -> Result<[f64; 4], String> {
        let ([a, b, c, d, e, f], w, h) =
            page_transform(page.view_box, page.user_unit, 1., page.rotation);
        let det = a * d - b * c;
        if !self.valid_label(page, rotation) || det == 0. || w <= 0. || h <= 0. {
            return Err("Invalid annotation recovery geometry".into());
        }
        let clamp = self.valid();
        let limit = |n: f64| if clamp { n.clamp(0., 1.) } else { n };
        let point = |left: f64, top: f64| {
            let x = limit(left) * w - e;
            let y = limit(top) * h - f;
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

    /// Moved by `dx`, `dy`. A move that ends at a page edge ends exactly there:
    /// the engine refuses a mark that a rounding error puts outside the page.
    pub(crate) fn translated(self, dx: f64, dy: f64) -> Self {
        const ROUNDING: f64 = 1e-9;
        let settle = |start: f64, span: f64| {
            let over = start + span - 1.;
            if (-ROUNDING..0.).contains(&start) {
                0.
            } else if span <= 1. && over > 0. && over <= ROUNDING {
                let start = 1. - span;
                if start + span > 1. {
                    start.next_down()
                } else {
                    start
                }
            } else {
                start
            }
        };
        Self {
            left: settle(self.left + dx, self.width),
            top: settle(self.top + dy, self.height),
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
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(Error::new("selection-empty", "Select text to highlight"));
    }
    let point = |x, y| ((a * x + c * y + e) / w, (b * x + d * y + f) / h);
    let mut lines = Vec::new();
    for &quad in quads {
        if !quad.iter().all(|n| n.is_finite()) {
            continue;
        }
        let [x0, y0, x1, y1, x2, y2, x3, y3] = quad;
        let corners = [point(x0, y0), point(x1, y1), point(x2, y2), point(x3, y3)];
        if !corners.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
            continue;
        }
        let min_x = corners
            .iter()
            .map(|(x, _)| *x)
            .fold(f64::INFINITY, f64::min);
        let max_x = corners
            .iter()
            .map(|(x, _)| *x)
            .fold(f64::NEG_INFINITY, f64::max);
        let min_y = corners
            .iter()
            .map(|(_, y)| *y)
            .fold(f64::INFINITY, f64::min);
        let max_y = corners
            .iter()
            .map(|(_, y)| *y)
            .fold(f64::NEG_INFINITY, f64::max);
        let left = min_x.clamp(0.0, 1.0);
        let right = max_x.clamp(0.0, 1.0);
        let top = min_y.clamp(0.0, 1.0);
        let bottom = max_y.clamp(0.0, 1.0);
        let width = right - left;
        let height = bottom - top;
        if !(width > 1e-9 && height > 1e-9) {
            continue;
        }
        lines.push(Rect {
            left,
            top,
            width,
            height,
        });
    }
    let bounds = lines
        .iter()
        .copied()
        .reduce(Rect::union)
        .ok_or_else(|| Error::new("selection-empty", "Select text to highlight"))?;
    Ok((bounds, lines))
}

/// Whether two marker rectangles share area (strictly: touching edges do not).
pub(crate) fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.left < b.left + b.width
        && b.left < a.left + a.width
        && a.top < b.top + b.height
        && b.top < a.top + a.height
}

/// An axis-aligned union of `rects` whose rectangles never overlap (`unionTextMarkupGeometry`): bands
/// between successive edges, each split into its covered runs, with equal runs of adjacent bands joined.
/// When existing highlights must stay separate, omit their coverage from the new runs.
pub(crate) fn union(
    lines: &[Rect],
    existing: impl IntoIterator<Item = Rect>,
    separate: bool,
) -> Vec<Rect> {
    let round = |v: f64| (v * 1e6).round() / 1e6;
    let rects: Vec<_> = lines
        .iter()
        .copied()
        .chain(existing)
        .enumerate()
        .filter_map(|(i, r)| {
            let left = round(r.left);
            let top = round(r.top);
            let right = round(r.left + r.width);
            let bottom = round(r.top + r.height);
            (right > left && bottom > top)
                .then_some(([left, top, right, bottom], separate && i >= lines.len()))
        })
        .collect();
    let mut ys: Vec<f64> = rects.iter().flat_map(|(r, _)| [r[1], r[3]]).collect();
    ys.sort_by(f64::total_cmp);
    ys.dedup();
    let mut out: Vec<Rect> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for band in ys.windows(2) {
        let (top, bottom) = (band[0], band[1]);
        let mut edges: Vec<_> = rects
            .iter()
            .filter(|(r, _)| r[1] <= top && bottom <= r[3])
            .flat_map(|(r, exclude)| [(r[0], *exclude, 1), (r[2], *exclude, -1)])
            .collect();
        edges.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<[f64; 2]> = Vec::new();
        let (mut covered, mut excluded) = (0, 0);
        for pair in edges.windows(2) {
            let (left, exclude, delta) = pair[0];
            let right = pair[1].0;
            if exclude {
                excluded += delta;
            } else {
                covered += delta;
            }
            if covered > 0 && excluded == 0 && left < right {
                match merged.last_mut() {
                    Some(last) if left == last[1] => last[1] = right,
                    _ => merged.push([left, right]),
                }
            }
        }
        let mut next = Vec::new();
        for [left, right] in merged {
            let joined = open.iter().copied().find(|&i| {
                let r = &out[i];
                r.left == left && r.left + r.width == right && (r.top + r.height - top).abs() < 1e-9
            });
            match joined {
                Some(i) => {
                    out[i].height = bottom - out[i].top;
                    next.push(i);
                }
                None => {
                    out.push(Rect {
                        left,
                        top,
                        width: right - left,
                        height: bottom - top,
                    });
                    next.push(out.len() - 1);
                }
            }
        }
        open = next;
    }
    out
}

#[cfg(test)]
mod union_tests {
    use super::{Rect, overlaps, union};

    fn r(left: f64, top: f64, width: f64, height: f64) -> Rect {
        Rect {
            left,
            top,
            width,
            height,
        }
    }

    #[test]
    fn an_expanded_highlight_becomes_one_rectangle_and_disjoint_lines_stay_apart() {
        let first = r(0.1, 0.1, 0.2, 0.02);
        let wider = r(0.1, 0.1, 0.3, 0.02);
        assert!(overlaps(&first, &wider));
        let joined = union(&[first, wider], [], false);
        assert_eq!(joined.len(), 1);
        let close = |a: &Rect, b: &Rect| {
            (a.left - b.left).abs() < 1e-9
                && (a.top - b.top).abs() < 1e-9
                && (a.width - b.width).abs() < 1e-9
                && (a.height - b.height).abs() < 1e-9
        };
        assert!(close(&joined[0], &wider), "{joined:?}");
        let below = r(0.1, 0.2, 0.2, 0.02);
        assert!(!overlaps(&first, &below));
        let apart = union(&[first, below], [], false);
        assert!(apart.len() == 2 && close(&apart[0], &first) && close(&apart[1], &below));
        // Touching edges are not an overlap.
        assert!(!overlaps(&first, &r(0.5, 0.1, 0.1, 0.02)));
        assert!(!overlaps(&r(0.0, 0.0, 0.25, 0.1), &r(0.25, 0.0, 0.25, 0.1)));
    }

    #[test]
    fn a_mark_moved_against_a_page_edge_stays_within_what_a_save_accepts() {
        let mut seed = 1_u64;
        let mut random = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1_u64 << 53) as f64
        };
        for round in 0..10_000 {
            let size = if round % 2 == 0 {
                20. / 595.
            } else {
                0.01 + 0.7 * random()
            };
            let rect = r(random() * (1. - size), random() * (1. - size), size, size);
            let press = random();
            for far in [2., -2.] {
                let (dx, dy) = crate::pilot_edit::kinds::clamp_delta(rect, (far, far));
                // A drag keeps the pointer's place, not the distance.
                let moved = rect.translated((press + dx) - press, (press + dy) - press);
                assert!(moved.left >= 0. && moved.top >= 0., "{rect:?} {moved:?}");
                assert!(
                    moved.left + moved.width <= 1. && moved.top + moved.height <= 1.,
                    "{rect:?} {moved:?}"
                );
            }
        }
        // A turned label may reach past the page on purpose.
        assert_eq!(r(0.5, 0.5, 0.6, 0.1).translated(0.2, -0.6).left, 0.7);
        assert!(r(0.5, 0.5, 0.6, 0.1).translated(0.2, -0.6).top < -0.09);
    }

    #[test]
    fn crossing_rectangles_split_into_bands_that_never_overlap() {
        let out = union(&[r(0.0, 0.0, 0.4, 0.2), r(0.2, 0.1, 0.4, 0.2)], [], false);
        for (i, a) in out.iter().enumerate() {
            for b in &out[i + 1..] {
                assert!(!overlaps(a, b), "{a:?} {b:?}");
            }
        }
        let area: f64 = out.iter().map(|r| r.width * r.height).sum();
        assert!((area - (0.08 + 0.08 - 0.02)).abs() < 1e-9, "{area}");
    }
}
