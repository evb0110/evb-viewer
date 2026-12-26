//! Track narrow ink runs down the page before connected components are
//! labelled. Otherwise a touching digit and a rule become one shape, and each
//! detached dash can itself be offered to the network as a digit.
use super::{numbers::MAX_DIGIT_HEIGHT, Stop};

/// A boundary even where the rule has a gap. Never ink for the network.
pub(super) const RULE: u32 = u32::MAX >> 1;
/// A trace too uncertain to remove. The page limit leaves the top bit
/// free even if every pixel gets its own component label.
pub(super) const POSSIBLE: u32 = 1 << 31;

struct Search<'a> {
    min_span: usize,
    gap: usize,
    // A zero limit makes this search evidence against joining only.
    cut_pen: usize,
    stop: Stop<'a>,
}

#[derive(Clone, Copy)]
struct Track {
    first: usize,
    left: usize,
    last: usize,
    rows: usize,
    breaks: usize,
    // Slopes consistent with the samples so far, allowing for pixel rounding
    // at both the first and the current row.
    lo: f64,
    hi: f64,
}

impl Track {
    fn extend(mut self, x: usize, y: usize) -> Option<Self> {
        let dx = x as f64 - self.left as f64;
        let dy = (y - self.first) as f64;
        self.lo = self.lo.max((dx - 1.) / dy);
        self.hi = self.hi.min((dx + 1.) / dy);
        self.breaks += usize::from(y > self.last + 1);
        self.rows += 1;
        self.last = y;
        (self.lo <= self.hi).then_some(self)
    }

    fn mark(
        self,
        end: usize,
        pen: usize,
        search: &Search<'_>,
        width: usize,
        dark: &[bool],
        labels: &mut [u32],
    ) -> Result<(), String> {
        let span = self.last - self.first + 1;
        let repeated = self.breaks >= 2;
        let strong = span >= search.min_span && pen <= search.cut_pen;
        // Three equal dashes can be clipped at both ends, leaving
        // one full dash and two spaces. Across shorter gaps also allow
        // sparse dotted rules with some dots obscured by print.
        let coverage = if search.cut_pen == 0 { 3 } else { 5 };
        if self.rows * coverage < span || !strong && (!repeated || 3 * span < search.min_span) {
            return Ok(());
        }
        let column = |y: usize| {
            let f = (y - self.first) as f64 / (span - 1) as f64;
            let edge = self.left as f64 + f * (end as f64 - self.left as f64);
            // Each endpoint is rounded by at most half a pixel. The printed
            // edge must therefore be one of the two pixels bracketing the
            // estimate. Searching both sides of a rounded estimate instead
            // could pick the adjacent stroke of a double rule.
            let row = &dark[y * width..][..width];
            (edge.floor() as usize..=edge.ceil() as usize)
                .find(|&i| {
                    (i == 0 || !row[i - 1])
                        && (i + pen == width || !row[i + pen])
                        && row[i..i + pen].iter().all(|p| *p)
                })
                .unwrap_or_else(|| edge.round() as usize)
        };
        // A column of ones can look like a dashed line. Cut only the
        // connected stroke that touches print. A train of dots (average
        // height at most the pen width) has no such stems. Keep separating
        // the entire dotted rule on contact, including dots in the gaps
        // between the printed strokes of a digit.
        let dots = self.rows <= (self.breaks + 1) * pen;
        let mut start = self.first;
        let mut remove = strong && !repeated;
        for y in self.first..=self.last {
            if y % 256 == 0 {
                search.stop.check()?;
            }
            let x = column(y);
            if strong && repeated {
                let row = &dark[y * width..][..width];
                if !row[x..x + pen].iter().all(|p| *p) {
                    if !dots {
                        start = y + 1;
                        remove = false;
                    }
                } else if !remove && (x > 0 && row[x - 1] || x + pen < width && row[x + pen]) {
                    for prior in start..y {
                        if prior % 256 == 0 {
                            search.stop.check()?;
                        }
                        labels[prior * width + column(prior)..][..pen].fill(RULE);
                    }
                    remove = true;
                }
            }
            for label in &mut labels[y * width + x..][..pen] {
                if remove {
                    *label = RULE;
                } else if *label != RULE {
                    *label = POSSIBLE;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn mark_rules(
    dark: &[bool],
    width: usize,
    high: f64,
    labels: &mut [u32],
    stop: Stop<'_>,
) -> Result<(), String> {
    // Keep separate tracks by thickness, so a crossing stroke cannot
    // reset a rule. Even a weak trace must span one word height.
    let span = (high.ceil() as usize).max(2);
    if span > 3 * (dark.len() / width) {
        return Ok(());
    }
    let letters = high / 3.;
    // In the table samples, a two-pixel dot every eight rows at a
    // 20-pixel letter height leaves a 14-row gap when one dot touches
    // type. At three degrees the next visible dot may shift one pixel.
    let gap = (letters * 0.7).ceil() as usize;
    // A divider next to a large digit can be thicker than the body
    // text suggests. Track the same pen ratio up to the largest eligible
    // digit, but only as evidence against joining across repeated strokes.
    let pen_limit = |height: f64| (height / 10.).ceil() as usize;
    let largest = MAX_DIGIT_HEIGHT * letters;
    let pens = pen_limit(largest);
    let strict = Search {
        min_span: span,
        gap,
        cut_pen: pen_limit(letters),
        stop,
    };
    trace(dark, width, pens, labels, &strict)?;

    // A dash can be as tall as a digit, with an equal space after it.
    // Track those repetitions separately so extending across a long gap
    // can neither cut ink nor displace a shorter, reliable track.
    let dashed = Search {
        gap: largest.ceil() as usize,
        cut_pen: 0,
        ..strict
    };
    trace(dark, width, pens, labels, &dashed)
}

fn trace(
    dark: &[bool],
    width: usize,
    pens: usize,
    labels: &mut [u32],
    search: &Search<'_>,
) -> Result<(), String> {
    let slope = 3_f64.to_radians().tan();
    let reach = ((search.gap + 1) as f64 * slope).ceil() as usize;
    let mut active: Vec<Option<Track>> = vec![None; width * pens];
    for (y, row) in dark.chunks_exact(width).enumerate() {
        search.stop.check()?;
        let mut x = 0;
        while x < width {
            if !row[x] {
                x += 1;
                continue;
            }
            let left = x;
            while x < width && row[x] {
                x += 1;
            }
            let pen = x - left;
            if pen > pens {
                continue;
            }
            let tracks = &mut active[(pen - 1) * width..][..width];
            let previous = (left.saturating_sub(reach)..(left + reach + 1).min(width))
                .filter_map(|i| {
                    let track = tracks[i]?;
                    let dy = y - track.last;
                    if dy == 0
                        || dy > search.gap + 1
                        || i.abs_diff(left) > (dy as f64 * slope).ceil() as usize
                    {
                        return None;
                    }
                    Some((i, track.extend(left, y)?))
                })
                .min_by_key(|(i, _)| i.abs_diff(left));
            let next = if let Some((i, continued)) = previous {
                tracks[i] = None;
                continued
            } else {
                Track {
                    first: y,
                    left,
                    last: y,
                    rows: 1,
                    breaks: 0,
                    lo: -slope,
                    hi: slope,
                }
            };
            if let Some(done) = tracks[left].replace(next) {
                done.mark(left, pen, search, width, dark, labels)?;
            }
        }
    }
    for (i, track) in active.into_iter().enumerate() {
        if i % 256 == 0 {
            search.stop.check()?;
        }
        if let Some(done) = track {
            done.mark(i % width, 1 + i / width, search, width, dark, labels)?;
        }
    }
    Ok(())
}
