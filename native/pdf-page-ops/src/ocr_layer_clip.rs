//! Only the interior of a clip is evidence of a scan. Keep it as page-space
//! rectangles so separate draws, nested clips and Forms use the same union.
use super::{object_to_f64, ContentOperation, Object, PdfMatrix, PdfRect};
use crate::ocr_layer::visibility::{intersect_positive_rect, MAX_IMAGE_COVERAGE_RECTS};
use crate::viewer_paths::FillRule;
use std::rc::Rc;

pub(crate) type Clip = Rc<[PdfRect]>;
type Point = [f64; 2];
type Cubic = [Point; 4];

fn point(m: PdfMatrix, x: f64, y: f64) -> Option<Point> {
    let p = [m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f];
    p.iter().all(|v| v.is_finite()).then_some(p)
}

/// The current path, unlike the active clip, is not saved by q or restored by Q.
#[derive(Clone, Default)]
pub(super) struct ClipPath {
    start: Option<Point>,
    current: Option<Point>,
    edges: Vec<Cubic>,
    invalid: bool,
    pub(super) rule: Option<FillRule>,
}

impl ClipPath {
    fn curve(&mut self, edge: Cubic) {
        self.current = Some(edge[3]);
        if edge.iter().all(|p| p[1] == edge[0][1]) {
            return;
        }
        if self.edges.len() == MAX_IMAGE_COVERAGE_RECTS {
            self.invalid = true;
        } else {
            self.edges.push(edge);
        }
    }

    fn line(&mut self, end: Point) {
        if let Some(from) = self.current {
            self.curve([from, from, end, end]);
        } else {
            self.invalid = true;
        }
    }

    fn close(&mut self) {
        if let Some(start) = self.start {
            self.line(start);
        }
    }

    fn begin(&mut self, start: Point) {
        self.close();
        self.start = Some(start);
        self.current = Some(start);
    }

    fn rectangle(&mut self, m: PdfMatrix, [x1, y1, x2, y2]: [f64; 4]) -> Option<()> {
        self.begin(point(m, x1, y1)?);
        self.line(point(m, x2, y1)?);
        self.line(point(m, x2, y2)?);
        self.line(point(m, x1, y2)?);
        self.close();
        Some(())
    }

    pub(super) fn form_box(ctm: PdfMatrix, bounds: [f64; 4], parent: &Clip) -> Clip {
        let mut path = Self::default();
        if path.rectangle(ctm, bounds).is_none() {
            return Clip::default();
        }
        path.intersect(parent, FillRule::NonZero)
    }

    pub(super) fn append(&mut self, op: &ContentOperation, ctm: Option<PdfMatrix>) {
        if matches!(op.operator.as_str(), "W" | "W*") {
            self.invalid |= !op.operands.is_empty();
            self.rule = Some(if op.operator == "W*" {
                FillRule::EvenOdd
            } else {
                FillRule::NonZero
            });
        } else if !self.invalid && self.read(op, ctm).is_none() {
            self.invalid = true;
        }
    }

    fn read(&mut self, op: &ContentOperation, ctm: Option<PdfMatrix>) -> Option<()> {
        let m = ctm?;
        let num = |v: &Object| object_to_f64(v).ok().filter(|v| v.is_finite());
        let pair = |x, y| point(m, num(x)?, num(y)?);
        match (op.operator.as_str(), op.operands.as_slice()) {
            ("m", [x, y]) => self.begin(pair(x, y)?),
            ("l", [x, y]) => self.line(pair(x, y)?),
            ("h", []) if self.start.is_some() => self.close(),
            ("re", [x, y, w, h]) => {
                let (x, y, w, h) = (num(x)?, num(y)?, num(w)?, num(h)?);
                self.rectangle(m, [x, y, x + w, y + h])?;
            }
            ("c", [a, b, c, d, x, y]) => {
                self.curve([self.current?, pair(a, b)?, pair(c, d)?, pair(x, y)?])
            }
            ("v", [a, b, x, y]) => {
                self.curve([self.current?, self.current?, pair(a, b)?, pair(x, y)?])
            }
            ("y", [a, b, x, y]) => {
                self.curve([self.current?, pair(a, b)?, pair(x, y)?, pair(x, y)?])
            }
            _ => return None,
        }
        Some(())
    }

    pub(super) fn intersect(mut self, old: &Clip, rule: FillRule) -> Clip {
        self.close();
        if self.invalid {
            return Clip::default();
        }
        if self.start.is_none() {
            return old.clone();
        }
        // Bound the sweep even for complex paths. Split sloping edges only
        // when clipping, never while reading ordinary vector artwork.
        let depth = (MAX_IMAGE_COVERAGE_RECTS / self.edges.len().max(1))
            .ilog2()
            .min(5);
        let mut pieces = Vec::new();
        for edge in self.edges {
            subdivide(edge, depth, &mut pieces);
        }
        let mut ys: Vec<_> = pieces.iter().flat_map(|e| [e[0][1], e[3][1]]).collect();
        ys.sort_unstable_by(f64::total_cmp);
        ys.dedup();
        let mut result = Vec::new();
        let mut crossings = Vec::new();
        for band in ys.windows(2) {
            let (y1, y2) = (band[0], band[1]);
            crossings.clear();
            for edge in &pieces {
                // A cubic stays inside the box of its control points. Inside
                // that box the crossing is uncertain. Beyond it the net change
                // in winding depends only on which side its endpoints are on.
                if edge.iter().all(|p| p[1] <= y1) || edge.iter().all(|p| p[1] >= y2) {
                    continue;
                }
                let xs = edge.iter().map(|p| p[0]);
                let left = xs.clone().fold(f64::INFINITY, f64::min);
                let right = xs.fold(f64::NEG_INFINITY, f64::max);
                let delta = i32::from(edge[3][1] >= y2) - i32::from(edge[0][1] >= y2);
                crossings.push((left, right, delta));
            }
            crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            let mut x1 = f64::NEG_INFINITY;
            for &(x2, right, delta) in &crossings {
                let inside = match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding % 2 != 0,
                };
                if inside && x1 < x2 {
                    let rect = PdfRect { x1, y1, x2, y2 };
                    for &prev in old.iter() {
                        if let Some(piece) = intersect_positive_rect(rect, prev) {
                            result.push(piece);
                            if result.len() == MAX_IMAGE_COVERAGE_RECTS {
                                return result.into();
                            }
                        }
                    }
                }
                x1 = x1.max(right);
                winding += delta;
            }
        }
        result.into()
    }
}

fn subdivide([a, b, c, d]: Cubic, depth: u32, out: &mut Vec<Cubic>) {
    if depth == 0 || (a[0] == b[0] && a[0] == c[0] && a[0] == d[0]) {
        out.push([a, b, c, d]);
        return;
    }
    let mid = |p: Point, q: Point| [p[0].midpoint(q[0]), p[1].midpoint(q[1])];
    let (ab, bc, cd) = (mid(a, b), mid(b, c), mid(c, d));
    let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
    let center = mid(abc, bcd);
    subdivide([a, ab, abc, center], depth - 1, out);
    subdivide([center, bcd, cd, d], depth - 1, out);
}
