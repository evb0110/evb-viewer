//! Track narrow ink runs down the page before connected components are
//! labelled. Otherwise a touching digit and a rule become one shape, and each
//! detached dash can itself be offered to the network as a digit.
use super::Stop;

/// A boundary even where the rule has a gap. Never ink for the network.
pub(super) const RULE: u32 = u32::MAX >> 1;
/// A trace too uncertain to remove. The page limit leaves the top bit
/// free even if every pixel gets its own component label.
pub(super) const POSSIBLE: u32 = 1 << 31;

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
        min_span: usize,
        width: usize,
        dark: &[bool],
        labels: &mut [u32],
    ) {
        let span = self.last - self.first + 1;
        // The sparsest dots cover one row in four, less the dots hidden
        // where print touches the rule.
        let repeated = self.breaks >= 2;
        if self.rows * 5 < span || span < min_span && (!repeated || 3 * span < min_span) {
            return;
        }
        let edge_at = |y: usize| {
            let f = (y - self.first) as f64 / (span - 1) as f64;
            self.left as f64 + f * (end as f64 - self.left as f64)
        };
        // Three aligned strokes spanning a word height can separate cells,
        // but can also be a column of ones. Keep their ink unless the long
        // trace has to be cut away from touching print.
        let touches = |y: usize| {
            let x = edge_at(y).round() as usize;
            let row = &dark[y * width..][..width];
            (x > 0 && row[x - 1] || x + pen < width && row[x + pen])
                && row[x..x + pen].iter().all(|p| *p)
        };
        let remove = span >= min_span && (!repeated || (self.first..=self.last).any(touches));
        for y in self.first..=self.last {
            let edge = edge_at(y);
            // Each endpoint is rounded by at most half a pixel. The printed
            // edge must therefore be one of the two pixels bracketing the
            // estimate. Searching both sides of a rounded estimate instead
            // could pick the adjacent stroke of a double rule.
            let row = &dark[y * width..][..width];
            let x = (edge.floor() as usize..=edge.ceil() as usize)
                .find(|&i| {
                    (i == 0 || !row[i - 1])
                        && (i + pen == width || !row[i + pen])
                        && row[i..i + pen].iter().all(|p| *p)
                })
                .unwrap_or_else(|| edge.round() as usize);
            for label in &mut labels[y * width + x..][..pen] {
                if remove {
                    *label = RULE;
                } else if *label != RULE {
                    *label = POSSIBLE;
                }
            }
        }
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
    let slope = 3_f64.to_radians().tan();
    let reach = ((gap + 1) as f64 * slope).ceil() as usize;
    let pens = (letters / 10.).ceil() as usize;
    let mut active: Vec<Option<Track>> = vec![None; width * pens];
    for (y, row) in dark.chunks_exact(width).enumerate() {
        stop.check()?;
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
                        || dy > gap + 1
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
                done.mark(left, pen, span, width, dark, labels);
            }
        }
    }
    for (i, track) in active.into_iter().enumerate() {
        if let Some(done) = track {
            done.mark(i % width, 1 + i / width, span, width, dark, labels);
        }
    }
    Ok(())
}
