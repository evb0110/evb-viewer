//! The path of a text mark in PDF points, shared by its saved appearance
//! and the desktop's pending mark. Neither rasterizer chooses its own wave.
type Point = (f64, f64);
type Quad = [Point; 4]; // TL, TR, BL, BR in the text's axes.

pub(crate) enum Segment {
    Line(Point),
    Curve(Point, Point, Point),
}

pub(crate) struct Stroke {
    pub width: f64,
    pub start: Point,
    end: Point,
    rise: Point,
    steps: usize,
}

impl Stroke {
    pub fn segments(&self) -> impl Iterator<Item = Segment> + '_ {
        let point = |at: f64, high: bool| {
            let lift = f64::from(high);
            (
                self.start.0 + at * (self.end.0 - self.start.0) + lift * self.rise.0,
                self.start.1 + at * (self.end.1 - self.start.1) + lift * self.rise.1,
            )
        };
        (0..self.steps).map(move |i| {
            if self.rise == (0., 0.) {
                return Segment::Line(self.end);
            }
            let n = self.steps as f64;
            let i0 = i as f64;
            let high = i % 2 != 0;
            // Horizontal tangents meet at each crest and trough.
            Segment::Curve(
                point((i0 + 1. / 3.) / n, high),
                point((i0 + 2. / 3.) / n, !high),
                point((i0 + 1.) / n, !high),
            )
        })
    }
}

fn joined(a: Quad, b: Quad) -> Option<Quad> {
    let [tl, _, bl, br] = a;
    let (x, y) = (br.0 - bl.0, br.1 - bl.1);
    let len = x.hypot(y);
    if len <= 0. {
        return None;
    }
    let (ux, uy) = (x / len, y / len);
    let along = |p: Point| (p.0 - bl.0) * ux + (p.1 - bl.1) * uy;
    let across = |p: Point| (p.1 - bl.1) * ux - (p.0 - bl.0) * uy;
    let height = across(tl);
    let tolerance = height.abs() * 0.025;
    let [left_top, right_top, left, right] = b;
    if across(left).abs() > tolerance
        || across(right).abs() > tolerance
        || (across(left_top) - height).abs() > tolerance
        || (across(right_top) - height).abs() > tolerance
        || along(right) <= along(left)
        || along(left) - len > height.abs() * 0.5
        || along(right) < -height.abs() * 0.5
    {
        return None;
    }
    let mut out = a;
    if along(left) < 0. {
        out[0] = left_top;
        out[2] = left;
    }
    if along(right) > len {
        out[1] = right_top;
        out[3] = right;
    }
    Some(out)
}

pub(crate) fn strokes<'a>(
    subtype: &'a str,
    quads: impl Iterator<Item = Quad> + 'a,
) -> impl Iterator<Item = Stroke> + 'a {
    let mut quads = quads.peekable();
    std::iter::from_fn(move || next_stroke(subtype, &mut quads))
}

fn next_stroke(
    subtype: &str,
    quads: &mut std::iter::Peekable<impl Iterator<Item = Quad>>,
) -> Option<Stroke> {
    loop {
        let mut quad = quads.next()?;
        while let Some(merged) = quads.peek().and_then(|b| joined(quad, *b)) {
            quad = merged;
            quads.next();
        }
        let [tl, tr, bl, br] = quad;
        let (dx, dy) = (br.0 - bl.0, br.1 - bl.1);
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 {
            continue;
        }
        let (ux, uy) = (dx / len, dy / len);
        let height = ((tl.1 + tr.1 - bl.1 - br.1) * ux - (tl.0 + tr.0 - bl.0 - br.0) * uy) / 2.;
        if !height.is_finite() || height.abs() <= 1e-6 {
            continue;
        }
        let (nx, ny) = (-uy * height.signum(), ux * height.signum());
        let height = height.abs();
        let wave = subtype == "Squiggly";
        let width = (if wave {
            (0.03 * height).clamp(0.2, 0.55)
        } else {
            1.0_f64
        })
        .min(height * 0.25)
        .min(len * 0.5);
        let inset = width / 2.;
        let (mut start, mut end) = if subtype == "StrikeOut" {
            (
                ((tl.0 + bl.0) / 2., (tl.1 + bl.1) / 2.),
                ((tr.0 + br.0) / 2., (tr.1 + br.1) / 2.),
            )
        } else {
            (
                (bl.0 + inset * nx, bl.1 + inset * ny),
                (br.0 + inset * nx, br.1 + inset * ny),
            )
        };
        start.0 += inset * ux;
        start.1 += inset * uy;
        end.0 -= inset * ux;
        end.1 -= inset * uy;
        let lift = if wave { (height * 0.06).min(1.3) } else { 0. };
        let steps = if wave {
            ((len - width) / (lift * 2.).max(1.5))
                .ceil()
                .clamp(1., 4096.) as usize
        } else {
            1
        };
        return Some(Stroke {
            width,
            start,
            end,
            rise: (lift * nx, lift * ny),
            steps,
        });
    }
}
