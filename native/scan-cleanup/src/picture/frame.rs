//! A corroborated photo mask is a search window, not a physical frame.
//! Vote on the first sustained transition from surrounding paper along
//! independent scan lines. An interior horizon must never move an uncertain
//! edge into the photo.
use super::{rectangle_addition_contains_text_line, rectangle_addition_matches_tone};
use crate::io::png::RgbImage;
use scan_primitives::{BinaryImage, ComponentMap, GrayImage};

pub(crate) struct PhotoFrameRefinement {
    pub(crate) owner: BinaryImage,
    pub(crate) trimmed_paper: BinaryImage,
}

#[derive(Clone, Copy)]
struct Window {
    lo: [usize; 2],
    hi: [usize; 2],
}

impl Window {
    fn span(self, axis: usize) -> usize {
        self.hi[axis] - self.lo[axis] + 1
    }

    fn samples(self, axis: usize) -> impl Iterator<Item = usize> {
        (self.lo[axis]..=self.hi[axis]).step_by(self.span(axis).div_ceil(48))
    }
}

#[derive(Clone, Copy)]
struct Line {
    slope: f64,
    offset: f64,
}
impl Line {
    fn at(self, q: usize) -> f64 {
        self.offset + self.slope * q as f64
    }
}

// Fit the sampled first transitions, tolerating isolated marks on the paper.
// Require support from half the whole side, not just half the surviving votes.
fn fit(votes: &[(usize, usize)], total: usize) -> Option<Line> {
    if votes.len() * 2 < total {
        return None;
    }
    let mut best = None;
    let mut support = 0;
    for (i, &(q, p)) in votes.iter().enumerate() {
        for &(r, t) in &votes[i + 1..] {
            let slope = (t as f64 - p as f64) / (r - q) as f64;
            if slope.abs() > 0.12 {
                continue;
            }
            let line = Line {
                slope,
                offset: p as f64 - slope * q as f64,
            };
            let count = votes
                .iter()
                .filter(|&&(x, y)| (line.at(x) - y as f64).abs() <= 0.85)
                .count();
            if count > support {
                best = Some(line);
                support = count;
                if count == votes.len() {
                    return best;
                }
            }
        }
    }
    best.filter(|_| support * 2 >= total)
}

struct Frame {
    bounds: Window,
    sides: [[Option<Line>; 2]; 2],
}
impl Frame {
    fn contains(&self, x: usize, y: usize) -> bool {
        let p = [x, y];
        (0..2).all(|axis| {
            let q = p[1 - axis];
            let v = p[axis];
            v >= self.bounds.lo[axis]
                && v <= self.bounds.hi[axis]
                && self.sides[axis][0].is_none_or(|l| v as f64 >= l.at(q) - 0.9)
                && self.sides[axis][1].is_none_or(|l| v as f64 <= l.at(q) + 0.9)
        })
    }
}

struct Scan<'a> {
    gray: &'a GrayImage,
    rgb: Option<&'a RgbImage>,
    paper: [u8; 3],
    reach: usize,
}

impl Scan<'_> {
    fn color(&self, x: usize, y: usize) -> [u8; 3] {
        self.rgb
            .map_or_else(|| [self.gray.get(x, y); 3], |rgb| rgb.get(x, y))
    }

    fn contrast(&self, axis: usize, p: usize, q: usize) -> u8 {
        let (x, y) = if axis == 0 { (p, q) } else { (q, p) };
        let c = self.color(x, y);
        (0..3).map(|i| c[i].abs_diff(self.paper[i])).max().unwrap()
    }

    fn paper_around(&self, w: Window) -> [u8; 3] {
        let mut samples = Vec::new();
        for x in w.samples(0) {
            for y in [
                w.lo[1].saturating_sub(self.reach * 2),
                (w.hi[1] + self.reach * 2).min(self.gray.height() - 1),
            ] {
                samples.push(self.color(x, y));
            }
        }
        for y in w.samples(1) {
            for x in [
                w.lo[0].saturating_sub(self.reach * 2),
                (w.hi[0] + self.reach * 2).min(self.gray.width() - 1),
            ] {
                samples.push(self.color(x, y));
            }
        }
        let mid = samples.len() / 2;
        std::array::from_fn(|i| samples.select_nth_unstable_by_key(mid, |c| c[i]).1[i])
    }

    fn side(&self, w: Window, axis: usize, high: bool) -> Option<Line> {
        let limit = [self.gray.width(), self.gray.height()][axis] - 1;
        let bound = if high { w.hi[axis] } else { w.lo[axis] };
        let inward = (self.reach * 4 / 3).min(w.span(axis) / 3);
        // Missing pale sky can extend several detector tiles beyond the
        // dark seed. Stop searching as soon as we find surrounding paper.
        let outward = (3 * self.reach).min(w.span(axis));
        let outside = if high {
            (bound + outward).min(limit)
        } else {
            bound.saturating_sub(outward)
        };
        // Walk outward from the seed to the nearest paper first so a
        // neighbouring photo beyond a narrow gap cannot vote on this side.
        let distance = outside.abs_diff(bound) + inward;
        let mut votes = Vec::new();
        let mut total = 0;
        for q in w.samples(1 - axis) {
            total += 1;
            let mut run = 0;
            let start = (0..=outside.abs_diff(bound))
                .rev()
                .find(|&d| {
                    let p = if high { outside - d } else { outside + d };
                    self.contrast(axis, p, q) < 2
                })
                .unwrap_or(0);
            for d in start..=distance {
                let p = if high { outside - d } else { outside + d };
                if self.contrast(axis, p, q) < 2 {
                    run = 0;
                    continue;
                }
                run += 1;
                if run == 3 {
                    if d > 2 || outside == 0 || outside == limit {
                        votes.push((q, if high { p + 2 } else { p - 2 }));
                    }
                    break;
                }
            }
        }
        fit(&votes, total)
    }

    // A tile halo can join two photographs. Only split if each half
    // independently proves a frame, including its side at the gap.
    fn frames(&self, w: Window) -> Option<Vec<Frame>> {
        let whole = self.frame(w)?;
        let outer = whole.bounds;
        for axis in 0..2 {
            let margin = outer.span(axis) / 5;
            let mut gap = 0;
            for p in outer.lo[axis] + margin..=outer.hi[axis] - margin {
                if outer
                    .samples(1 - axis)
                    .all(|q| self.contrast(axis, p, q) < 2)
                {
                    gap += 1;
                    continue;
                }
                if gap >= 4 {
                    let mut first = outer;
                    let mut second = outer;
                    first.hi[axis] = p - gap - 1;
                    second.lo[axis] = p;
                    if let (Some(a), Some(b)) = (self.frame(first), self.frame(second)) {
                        if a.sides[axis][1].is_some()
                            && b.sides[axis][0].is_some()
                            && a.bounds.hi[axis] == first.hi[axis]
                            && b.bounds.lo[axis] == second.lo[axis]
                        {
                            return Some(vec![a, b]);
                        }
                    }
                }
                gap = 0;
            }
        }
        Some(vec![whole])
    }

    fn frame(&self, w: Window) -> Option<Frame> {
        let mut fitted = w;
        let mut confirmed = 0;
        let mut sides = [[None; 2]; 2];
        let fit_pair =
            |axis: usize, pair: &mut [Option<Line>; 2], fitted: &mut Window, search: Window| {
                let limit = [self.gray.width(), self.gray.height()][axis] - 1;
                for (end, side) in pair.iter_mut().enumerate() {
                    *side = self.side(search, axis, end == 1);
                    if let Some(l) = side {
                        let a = l.at(search.lo[1 - axis]);
                        let b = l.at(search.hi[1 - axis]);
                        if end == 0 {
                            fitted.lo[axis] = a.min(b).floor() as usize;
                        } else {
                            fitted.hi[axis] = (a.max(b).ceil() as usize).min(limit);
                        }
                    }
                }
                (fitted.hi[axis].saturating_sub(fitted.lo[axis]) >= 8)
                    .then(|| pair.iter().flatten().count())
            };
        for (axis, pair) in sides.iter_mut().enumerate() {
            confirmed += fit_pair(axis, pair, &mut fitted, w)?;
        }
        // A shallow image may occupy less than half its padded window.
        // Count perpendicular votes between an established pair of sides.
        if confirmed == 2 {
            if let Some(axis) = sides
                .iter()
                .position(|pair| pair.iter().all(Option::is_none))
            {
                let search = fitted;
                confirmed += fit_pair(axis, &mut sides[axis], &mut fitted, search)?;
            }
        }
        if confirmed < 3 {
            return None;
        }
        // Sparse ink (including rules around a table) cannot establish a
        // photographic interior, even with four perfectly straight sides.
        let mut material = 0;
        let mut total = 0;
        for y in fitted.samples(1) {
            for x in fitted.samples(0) {
                total += 1;
                material += usize::from(self.contrast(0, x, y) > 12);
            }
        }
        (material * 5 >= total).then_some(Frame {
            bounds: fitted,
            sides,
        })
    }
}

pub(crate) fn refine_corroborated_photo_frames(
    gray: &GrayImage,
    rgb: Option<&RgbImage>,
    automatic: &BinaryImage,
    text: &BinaryImage,
    vicinity: &BinaryImage,
    dpi: f64,
) -> PhotoFrameRefinement {
    let mut owner = automatic.clone();
    let mut trimmed_paper = BinaryImage::new(gray.width(), gray.height());
    let map = ComponentMap::from_binary(automatic);
    let mut scan = Scan {
        gray,
        rgb: rgb.filter(|r| r.width() == gray.width() && r.height() == gray.height()),
        paper: [0; 3],
        reach: (dpi * 0.24).ceil() as usize,
    };
    for c in map.components() {
        let seed = Window {
            lo: [c.left, c.top],
            hi: [c.right, c.bottom],
        };
        let fitted = if seed.span(0).min(seed.span(1)) >= 16 {
            scan.paper = scan.paper_around(seed);
            scan.frames(seed)
        } else {
            None
        };
        let Some(frames) = fitted else {
            // No straight frame: retain the original tone-continuity decision.
            // A raw detector outline can leave holes in otherwise uniform paper.
            if c.area != seed.span(0) * seed.span(1)
                && !rectangle_addition_contains_text_line(
                    automatic, text, vicinity, c.left, c.top, c.right, c.bottom, dpi,
                )
                && rectangle_addition_matches_tone(
                    gray, &map, c.label, c.left, c.top, c.right, c.bottom,
                )
            {
                for y in c.top..=c.bottom {
                    owner.set_row_range(y, c.left, c.right);
                }
            }
            continue;
        };
        if frames.iter().any(|frame| {
            let [left, top] = frame.bounds.lo;
            let [right, bottom] = frame.bounds.hi;
            rectangle_addition_contains_text_line(
                automatic, text, vicinity, left, top, right, bottom, dpi,
            )
        }) {
            continue;
        }
        for y in c.top..=c.bottom {
            for x in c.left..=c.right {
                if !frames.iter().any(|w| w.contains(x, y)) && map.label_at(x, y) == c.label {
                    owner.set(x, y, false);
                    // Outside the frame, release ink to the page. Only paper
                    // may be removed from the other tone masks.
                    if !text.get(x, y) && scan.contrast(0, x, y) < 2 {
                        trimmed_paper.set(x, y, true);
                    }
                }
            }
        }
        for frame in frames {
            let [left, top] = frame.bounds.lo;
            let [right, bottom] = frame.bounds.hi;
            for y in top..=bottom {
                for x in left..=right {
                    if frame.contains(x, y) {
                        owner.set(x, y, true);
                    }
                }
            }
        }
    }
    PhotoFrameRefinement {
        owner,
        trimmed_paper,
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
