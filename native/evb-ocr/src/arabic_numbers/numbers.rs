//! Finds numbers in Arabic-Indic digits by the shape of their signs.
use super::{
    shapes::{Ink, Rows, Shape},
    Stop,
};
use evb_ml::arabic_digits::CLASSES;
use std::collections::HashSet;

/// Classes of the network: 1 to 10 are the digits 0 to 9.
const ZERO: i32 = 1;
const FIVE: i32 = 6;
const SLASH: i32 = 11;
const BRACKET: i32 = 12;
/// A decimal or thousands comma between two digits.
const COMMA: i32 = -1;
/// Widest gap between two digits of one number, in digit heights. Digits with
/// a wider gap may stand in two cells of a table.
const WIDEST_GAP: f64 = 0.5;
/// Tallest candidate digit, in body word heights.
pub(super) const MAX_DIGIT_HEIGHT: f64 = 2.2;
/// Shapes read before the next look at the Cancel button.
const BATCH: usize = 256;

/// What stands next to a number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Setting {
    /// A bracket on each side.
    Enclosed,
    /// Nothing close by.
    Free,
    Slash,
    /// A small mark close by.
    Near,
    /// A letter-sized shape close by, so this may be a part of a word.
    Tight,
}

#[derive(Clone, Debug)]
pub(super) struct Number {
    /// The digits from left to right.
    pub digits: Vec<Digit>,
    /// How many digits stand left of each decimal or thousands comma.
    pub commas: Vec<usize>,
    /// Certainty of the least certain digit, 0 to 1.
    pub certainty: f64,
    /// Left, top, right, bottom in pixels.
    pub bbox: [f64; 4],
    /// Height of a full digit.
    pub height: f64,
    pub setting: Setting,
    /// The digits stand so close that they are surely one number.
    pub whole: bool,
}

impl Number {
    /// Digits and commas.
    pub fn signs(&self) -> usize {
        self.digits.len() + self.commas.len()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Digit {
    pub value: u8,
    pub certainty: f64,
    pub bbox: [f64; 4],
}

#[derive(Clone, Copy)]
struct Sign {
    shape: Shape,
    class: i32,
    certainty: f64,
}

/// The shape that ended a number.
#[derive(Clone, Copy)]
struct End {
    shape: Shape,
    gap: f64,
    class: i32,
    bend: f64,
}

fn best(p: &[f32]) -> (i32, f64) {
    let mut top = (0, p[0]);
    for (i, v) in p.iter().enumerate() {
        if *v > top.1 {
            top = (i, *v);
        }
    }
    (top.0 as i32, f64::from(top.1))
}

pub(super) fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.),
    }
}

struct Reader<'a> {
    ink: &'a Ink,
    boxes: Vec<[f64; 4]>,
}

/// One number while it grows from its clearest digit to both sides.
struct Growing {
    height: f64,
    signs: Vec<Sign>,
    ignored: HashSet<u32>,
    uncertain_edge: bool,
    /// Left, then right.
    stops: [Option<End>; 2],
}

/// A shape of the size of a digit that no well read word covers.
fn may_be_digit(shape: &Shape, letters: f64, sure: &[[f64; 4]], rows: &Rows) -> bool {
    let (w, h) = (shape.width(), shape.height());
    let [l, t, r, b] = shape.bbox.map(f64::from);
    let (x, y) = ((l + r) / 2., (t + b) / 2.);
    h > 0.22 * letters
        && h < MAX_DIGIT_HEIGHT * letters
        && w < 1.3 * h
        && !rows.between(y, y).into_iter().any(|i| {
            let s = sure[i];
            s[0] < x && x < s[2] && s[1] < y && y < s[3]
        })
}

/// Numbers in reading direction left to right. `letters` is the usual height
/// of a word on the page and `sure` the boxes of words that were read with
/// good certainty and hold no digits. Looks at `stop` between batches.
pub(super) fn find(
    ink: &Ink,
    letters: f64,
    sure: &[[f64; 4]],
    stop: Stop<'_>,
) -> Result<Vec<Number>, String> {
    let rows = Rows::new(sure, letters);
    let reader = Reader {
        ink,
        boxes: ink.shapes.iter().map(|s| s.bbox.map(f64::from)).collect(),
    };
    let candidates: Vec<Shape> = ink
        .shapes
        .iter()
        .filter(|shape| {
            may_be_digit(shape, letters, sure, &rows) && !ink.possible_rule(shape, shape)
        })
        .copied()
        .collect();
    let mut seeds = Vec::new();
    for batch in candidates.chunks(BATCH) {
        stop.check()?;
        for (shape, p) in batch.iter().zip(ink.classify_all(batch)) {
            let (class, certainty) = best(&p);
            if class > ZERO && class < SLASH && certainty >= 0.5 {
                seeds.push(Sign {
                    shape: *shape,
                    class,
                    certainty,
                });
            }
        }
    }
    seeds.sort_by(|a, b| b.certainty.total_cmp(&a.certainty));
    let mut seen = HashSet::new();
    let mut numbers = Vec::new();
    for (i, seed) in seeds.into_iter().enumerate() {
        if i % BATCH == 0 {
            stop.check()?;
        }
        if seen.contains(&seed.shape.label) {
            continue;
        }
        let grown = reader.grow(seed);
        seen.extend(grown.signs.iter().map(|s| s.shape.label));
        seen.extend(&grown.ignored);
        numbers.extend(grown.numbers());
    }
    Ok(numbers)
}

impl Reader<'_> {
    fn grow(&self, seed: Sign) -> Growing {
        // The Arabic five is lower than the other digits.
        let scale = if seed.class == FIVE { 1.35 } else { 1. };
        let mut run = Growing {
            height: seed.shape.height() * scale,
            signs: vec![seed],
            ignored: HashSet::new(),
            uncertain_edge: false,
            stops: [None, None],
        };
        for side in [-1., 1.] {
            let mut last = seed.shape;
            while let Some(next) = self.step(&mut run, &seed.shape, &last, side) {
                last = next;
            }
        }
        run.signs.sort_by_key(|s| s.shape.bbox[0]);
        run
    }

    /// Shapes beside `last` on the line of the seed, with their distance.
    fn neighbors(&self, run: &Growing, seed: &Shape, last: &Shape, side: f64) -> Vec<(usize, f64)> {
        let h = run.height;
        let [left, _, right, _] = last.bbox.map(f64::from);
        let [_, top, _, bottom] = seed.bbox.map(f64::from);
        self.ink
            .between(top - 0.25 * h, bottom + 0.25 * h)
            .into_iter()
            .filter_map(|i| {
                let b = self.boxes[i];
                let gap = if side > 0. { b[0] - right } else { left - b[2] };
                let label = self.ink.shapes[i].label;
                (gap > -0.25 * h
                    && gap < h
                    && (b[0] + b[2]) / 2. * side > (left + right) / 2. * side
                    && b[1] < bottom + 0.25 * h
                    && b[3] > top - 0.25 * h
                    && !run.ignored.contains(&label)
                    && run.signs.iter().all(|s| s.shape.label != label))
                .then_some((i, gap))
            })
            .collect()
    }

    /// Takes the next shape on one side into the number. Returns the shape
    /// to go on from, or nothing when the number ends there.
    fn step(&self, run: &mut Growing, seed: &Shape, last: &Shape, side: f64) -> Option<Shape> {
        let h = run.height;
        let near = self.neighbors(run, seed, last, side);
        let (at, gap) = nearest(&near)?;
        let next = self.ink.shapes[at];
        if self.ink.possible_rule(&next, last) {
            run.uncertain_edge = true;
            return None;
        }
        if self.ink.has_rule_between(last, &next) {
            return None;
        }
        let (nw, nh) = (next.width(), next.height());
        let [left, top, right, bottom] = self.boxes[at];
        let [_, seed_top, _, seed_bottom] = seed.bbox.map(f64::from);
        let stop = |class: i32, bend: f64| {
            Some(End {
                shape: next,
                gap,
                class,
                bend,
            })
        };
        let end = usize::from(side > 0.);
        let bend = if 0.9 * h < nh && nh < 2.6 * h {
            self.ink.bend(&next, side)
        } else {
            0.
        };
        if bend > 0.09 {
            run.stops[end] = stop(BRACKET, bend);
            return None;
        }
        let mut p: [f32; CLASSES] = self.ink.classify(&next, h);
        let mut class = best(&p).0;
        if class >= SLASH {
            run.stops[end] = stop(class, bend);
            return None;
        }
        // In the old Leiden type 5, 7 and 8 are half as high as the others.
        if nh > 1.45 * h
            && nh < 2.4 * h
            && nw < 1.3 * nh
            && run
                .signs
                .iter()
                .all(|s| matches!(s.class, COMMA | ZERO | FIVE | 8 | 9))
        {
            let own = self.ink.classify(&next, nh);
            let (c, certainty) = best(&own);
            if matches!(c, 2 | 3 | 4 | 5 | 7 | 10)
                && certainty > 0.7
                && top - 0.35 * nh < seed_top
                && seed_bottom < bottom + 0.35 * nh
            {
                (p, class, run.height) = (own, c, nh);
            }
        } else if 0.35 * h < nh && nh < 0.75 * h && nw > 0.3 * h {
            let (c, certainty) = best(&self.ink.classify(&next, nh));
            let other = if class > 0 {
                f64::from(p[class as usize])
            } else {
                0.
            };
            if matches!(c, FIVE | 8 | 9) && certainty > other.max(0.7) {
                run.signs.push(Sign {
                    shape: next,
                    class: c,
                    certainty,
                });
                return Some(next);
            }
        }
        let h = run.height;
        let middle = (top + bottom) / 2.;
        let digit = if class == ZERO {
            nh < 0.6 * h && seed_top < middle && middle < seed_bottom
        } else {
            class > 0 && 0.55 * h < nh && nh < 1.45 * h
        };
        // Specks that touch the last digit are part of its print.
        if gap < 0.05 * h && nw.max(nh) < 0.75 * h && last.label != seed.label {
            run.ignored.insert(next.label);
            return Some(*last);
        }
        if !digit && nw.max(nh) < 0.55 * h {
            // A dot above or below the next digit.
            let covered = near.iter().any(|&(i, _)| {
                let b = self.boxes[i];
                i != at && b[2].min(right) - b[0].max(left) > -0.08 * h && b[3] - b[1] > 0.55 * h
            });
            if covered {
                run.ignored.insert(next.label);
                return Some(*last);
            }
            if middle > seed_top + 0.55 * h {
                let after: Vec<(usize, f64)> = near
                    .iter()
                    .filter_map(|&(i, _)| {
                        let b = self.boxes[i];
                        let gap = if side > 0. { b[0] - right } else { left - b[2] };
                        (i != at && gap > -0.1 * h && gap < 0.5 * h).then_some((i, gap))
                    })
                    .collect();
                if let Some((i, _)) = nearest(&after) {
                    let class = best(&self.ink.classify(&self.ink.shapes[i], h)).0;
                    if class > 0 && class < SLASH {
                        run.ignored.insert(next.label);
                        run.signs.push(Sign {
                            shape: next,
                            class: COMMA,
                            certainty: 1.,
                        });
                        return Some(next);
                    }
                }
            }
        }
        if !digit {
            run.stops[end] = stop(class, bend);
            return None;
        }
        run.signs.push(Sign {
            shape: next,
            class,
            certainty: f64::from(p[class as usize]),
        });
        Some(next)
    }
}

fn nearest(shapes: &[(usize, f64)]) -> Option<(usize, f64)> {
    let mut best: Option<(usize, f64)> = None;
    for &(i, gap) in shapes {
        if best.is_none_or(|(_, g)| gap < g) {
            best = Some((i, gap));
        }
    }
    best
}

fn without_outer_commas(mut signs: &[Sign]) -> &[Sign] {
    while let [first, rest @ ..] = signs {
        if first.class != COMMA {
            break;
        }
        signs = rest;
    }
    while let [rest @ .., last] = signs {
        if last.class != COMMA {
            break;
        }
        signs = rest;
    }
    signs
}

impl Growing {
    fn numbers(&self) -> Vec<Number> {
        let h = self.height;
        let signs = without_outer_commas(&self.signs);
        // Two numbers side by side: one gap is much wider than the others.
        let gaps: Vec<f64> = signs
            .windows(2)
            .map(|w| f64::from(w[1].shape.bbox[0] - w[0].shape.bbox[2]))
            .collect();
        let mut ends = Vec::new();
        for (i, gap) in gaps.iter().enumerate() {
            let others = gaps[..i].iter().chain(&gaps[i + 1..]).copied().collect();
            if let Some(usual) = median(others) {
                if *gap > 0.45 * h && *gap > 2.2 * usual.max(0.05 * h) {
                    ends.push(i + 1);
                }
            }
        }
        ends.push(signs.len());
        let mut start = 0;
        let mut out = Vec::new();
        for end in ends {
            let left = self.stops[0].filter(|_| start == 0);
            let right = self.stops[1].filter(|_| end == signs.len());
            if let Some(mut n) = number(&signs[start..end], h, [left, right]) {
                // An ambiguous edge allows aligned corrections only, never
                // filling a word or inserting a number on an empty row.
                n.whole &= !self.uncertain_edge;
                out.push(n);
            }
            start = end;
        }
        out
    }
}

fn number(signs: &[Sign], h: f64, stops: [Option<End>; 2]) -> Option<Number> {
    let signs = without_outer_commas(signs);
    let digits = || signs.iter().filter(|s| s.class != COMMA);
    // Dots alone are no number.
    if digits().all(|s| s.class == ZERO) {
        return None;
    }
    let edge = |i: usize| {
        signs
            .iter()
            .filter(|s| s.class != COMMA)
            .map(move |s| f64::from(s.shape.bbox[i]))
    };
    let bbox = [
        f64::from(signs.first()?.shape.bbox[0]),
        edge(1).fold(f64::INFINITY, f64::min),
        f64::from(signs.last()?.shape.bbox[2]),
        edge(3).fold(0., f64::max),
    ];
    let sides = stops.map(|stop| {
        let s = stop?;
        let height = s.shape.height();
        let low = f64::from(s.shape.bbox[1]) > bbox[1] + 0.5 * h && height < 0.8 * h;
        if s.class == BRACKET || height > 0.9 * h && s.bend > 0.045 {
            Some(Setting::Enclosed)
        } else if s.class == SLASH {
            Some(Setting::Slash)
        } else if height > 0.5 * h && s.gap < 0.3 * h && !low {
            Some(Setting::Tight)
        } else if height > 0.12 * h && s.gap < 0.4 * h {
            Some(Setting::Near)
        } else {
            None
        }
    });
    let any = |setting| sides.contains(&Some(setting));
    let setting = if sides == [Some(Setting::Enclosed); 2] {
        Setting::Enclosed
    } else if any(Setting::Tight) {
        Setting::Tight
    } else if any(Setting::Near) {
        Setting::Near
    } else if any(Setting::Slash) {
        Setting::Slash
    } else {
        Setting::Free
    };
    Some(Number {
        digits: digits()
            .map(|s| Digit {
                value: (s.class - ZERO) as u8,
                certainty: s.certainty,
                bbox: s.shape.bbox.map(f64::from),
            })
            .collect(),
        commas: (0..signs.len())
            .filter(|&i| signs[i].class == COMMA)
            .map(|i| signs[..i].iter().filter(|s| s.class != COMMA).count())
            .collect(),
        certainty: digits().map(|s| s.certainty).fold(1., f64::min),
        bbox,
        height: h,
        setting,
        whole: signs
            .windows(2)
            .all(|w| f64::from(w[1].shape.bbox[0] - w[0].shape.bbox[2]) <= WIDEST_GAP * h),
    })
}
