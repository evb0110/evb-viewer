//! Connected ink shapes of a page and the windows the digit network sees.
use super::{
    rules::{mark_rules, POSSIBLE, RULE},
    Stop,
};
use evb_ml::arabic_digits::{ArabicDigits, CLASSES, INPUT, WINDOW};

/// Side of the square whose mean decides what is ink.
const MEAN: usize = 51;
/// Side of a window in digit heights.
const SPAN: f64 = 2.8;
/// Pixels of one shape between two looks at the Cancel button.
const FILLED: usize = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shape {
    pub label: u32,
    /// Left, top, right, bottom in pixels.
    pub bbox: [i32; 4],
}

impl Shape {
    pub fn width(&self) -> f64 {
        f64::from(self.bbox[2] - self.bbox[0])
    }
    pub fn height(&self) -> f64 {
        f64::from(self.bbox[3] - self.bbox[1])
    }
}

pub(super) struct Ink {
    network: &'static ArabicDigits,
    width: usize,
    height: usize,
    labels: Vec<u32>,
    pub shapes: Vec<Shape>,
    rows: Rows,
}

/// Finds boxes by their height on the page without looking at all of them.
pub(super) struct Rows {
    band: f64,
    bands: Vec<Vec<usize>>,
}

impl Rows {
    pub fn new(boxes: &[[f64; 4]], band: f64) -> Self {
        let mut rows = Self {
            band: band.max(1.),
            bands: Vec::new(),
        };
        for (i, b) in boxes.iter().enumerate() {
            let (first, last) = (rows.band_of(b[1]), rows.band_of(b[3]));
            if rows.bands.len() <= last {
                rows.bands.resize(last + 1, Vec::new());
            }
            for band in &mut rows.bands[first..=last] {
                band.push(i);
            }
        }
        rows
    }

    fn band_of(&self, y: f64) -> usize {
        (y.max(0.) / self.band) as usize
    }

    /// Boxes that may touch the rows from `top` to `bottom`, in their order.
    pub fn between(&self, top: f64, bottom: f64) -> Vec<usize> {
        let last = (self.band_of(bottom) + 1).min(self.bands.len());
        let first = self.band_of(top).min(last);
        let mut found = self.bands[first..last].concat();
        found.sort_unstable();
        found.dedup();
        found
    }
}

/// Index of a sample beyond the edge, as if the page were mirrored there.
fn mirrored(i: isize, n: usize) -> usize {
    let period = 2 * n as isize;
    let i = i.rem_euclid(period);
    (if i < n as isize { i } else { period - 1 - i }) as usize
}

/// Sums of `MEAN` neighbors along one line.
fn running_sums(line: impl Fn(usize) -> u32, n: usize, mut put: impl FnMut(usize, u32)) {
    let half = (MEAN / 2) as isize;
    let at = |i: isize| line(mirrored(i, n));
    let mut sum: u32 = (-half..=half).map(at).sum();
    for i in 0..n {
        put(i, sum);
        sum += at(i as isize + half + 1);
        sum -= at(i as isize - half);
    }
}

fn ink(gray: &[u8], width: usize, height: usize, stop: Stop<'_>) -> Result<Vec<bool>, String> {
    let mut rows = vec![0u32; width * height];
    for (line, out) in gray.chunks_exact(width).zip(rows.chunks_exact_mut(width)) {
        stop.check()?;
        running_sums(|x| u32::from(line[x]), width, |x, sum| out[x] = sum);
    }
    let mut dark = vec![false; width * height];
    let area = (MEAN * MEAN) as f64;
    for x in 0..width {
        stop.check()?;
        running_sums(
            |y| rows[y * width + x],
            height,
            |y, sum| {
                let i = y * width + x;
                dark[i] = f64::from(gray[i]) < f64::from(sum) / area * 0.82 - 2.;
            },
        );
    }
    Ok(dark)
}

impl Ink {
    /// Shapes from `low` to `high` pixels large, numbered from the top. Fails
    /// only when the job was cancelled.
    pub fn new(
        network: &'static ArabicDigits,
        gray: &[u8],
        [width, height]: [usize; 2],
        low: f64,
        high: f64,
        stop: Stop<'_>,
    ) -> Result<Self, String> {
        let dark = ink(gray, width, height, stop)?;
        let mut labels = vec![0u32; width * height];
        mark_rules(&dark, width, high, &mut labels, stop)?;
        let mut shapes = Vec::new();
        let mut stack = Vec::new();
        let mut count = 0;
        for start in 0..dark.len() {
            if start % width == 0 {
                stop.check()?;
            }
            if !dark[start] || labels[start] & !POSSIBLE != 0 {
                continue;
            }
            count += 1;
            let [x, y] = [(start % width) as i32, (start / width) as i32];
            let mut bbox = [x, y, x + 1, y + 1];
            labels[start] |= count;
            stack.push(start as u32);
            let mut filled = 0;
            while let Some(i) = stack.pop() {
                filled += 1;
                if filled % FILLED == 0 {
                    stop.check()?;
                }
                let (x, y) = (i as usize % width, i as usize / width);
                let [bx, by] = [x as i32, y as i32];
                bbox = [
                    bbox[0].min(bx),
                    bbox[1].min(by),
                    bbox[2].max(bx + 1),
                    bbox[3].max(by + 1),
                ];
                for ny in y.saturating_sub(1)..(y + 2).min(height) {
                    for nx in x.saturating_sub(1)..(x + 2).min(width) {
                        let n = ny * width + nx;
                        if dark[n] && labels[n] & !POSSIBLE == 0 {
                            labels[n] |= count;
                            stack.push(n as u32);
                        }
                    }
                }
            }
            let shape = Shape { label: count, bbox };
            let (w, h) = (shape.width(), shape.height());
            if w.max(h) >= low && h <= high && w <= 1.5 * high {
                shapes.push(shape);
            }
        }
        let boxes: Vec<_> = shapes.iter().map(|s| s.bbox.map(f64::from)).collect();
        Ok(Self {
            network,
            width,
            height,
            labels,
            shapes,
            rows: Rows::new(&boxes, high / 3.),
        })
    }

    /// Indexes of the shapes that may touch the rows from `top` to `bottom`.
    pub fn between(&self, top: f64, bottom: f64) -> Vec<usize> {
        self.rows.between(top, bottom)
    }

    /// Class probabilities of a shape seen at the digit height `h`.
    pub fn classify(&self, shape: &Shape, h: f64) -> [f32; CLASSES] {
        self.network.classify(&self.window(shape, h))
    }

    /// Class probabilities of shapes seen at their own height.
    pub fn classify_all(&self, shapes: &[Shape]) -> Vec<[f32; CLASSES]> {
        self.network.classify_all(shapes.len(), |i| {
            self.window(&shapes[i], shapes[i].height())
        })
    }

    fn window(&self, shape: &Shape, h: f64) -> [f32; INPUT] {
        let reach = h * SPAN / 2.;
        let [l, t, r, b] = shape.bbox.map(f64::from);
        let left = ((l + r) / 2. - reach).round_ties_even() as isize;
        let top = ((t + b) / 2. - reach).round_ties_even() as isize;
        let side = ((2. * reach).round_ties_even() as usize).max(4);
        let label = |x: usize, y: usize| -> u32 {
            let (x, y) = (left + x as isize, top + y as isize);
            if x < 0 || y < 0 || x >= self.width as isize || y >= self.height as isize {
                return 0;
            }
            self.labels[y as usize * self.width + x as usize] & !POSSIBLE
        };
        let mut window = [0f32; INPUT];
        let (page, alone) = window.split_at_mut(WINDOW * WINDOW);
        shrink(side, |x, y| !matches!(label(x, y), 0 | RULE), page);
        shrink(side, |x, y| label(x, y) == shape.label, alone);
        window
    }

    /// Check the proposed digit itself as well as the gap leading to it.
    /// Even the last dash in a divider can look like a one.
    pub fn possible_rule(&self, next: &Shape, from: &Shape) -> bool {
        let left = next.bbox[0].min(from.bbox[0]) as usize;
        let right = next.bbox[2].max(from.bbox[2]) as usize;
        let y = (next.bbox[1] + next.bbox[3]) as usize / 2;
        self.labels[y * self.width + left..y * self.width + right]
            .iter()
            .any(|label| label & POSSIBLE != 0)
    }

    /// Whether a vertical rule, as between two cells, separates two shapes.
    pub fn has_rule_between(&self, a: &Shape, b: &Shape) -> bool {
        let (left, right) = if a.bbox[0] <= b.bbox[0] {
            (a, b)
        } else {
            (b, a)
        };
        let [from, to] = [left.bbox[2], right.bbox[0]].map(|v| v as usize);
        let top = a.bbox[1].min(b.bbox[1]) as usize;
        let bottom = a.bbox[3].max(b.bbox[3]) as usize;
        // A skewed rule may leave the gap or touch the print. Its trace
        // separates the centres even on a blank row between dashes.
        let center = |s: &Shape| ((s.bbox[0] + s.bbox[2]) / 2) as usize;
        let row = (top + bottom) / 2 * self.width;
        let (x1, x2) = (center(left), center(right));
        if self.labels[row + x1.min(x2)..=row + x1.max(x2)].contains(&RULE) {
            return true;
        }
        // Keep the local test for short solid dividers.
        let is_other = |label: u32| label != 0 && label != a.label && label != b.label;
        let crossed = (top..bottom)
            .filter(|y| (from..to).any(|x| is_other(self.labels[y * self.width + x] & !POSSIBLE)))
            .count();
        10 * crossed > 8 * (bottom - top)
    }

    /// How far the ends of a tall thin shape bend towards the number, in
    /// shape heights. `side` is -1 for a shape on the left of the number.
    pub fn bend(&self, shape: &Shape, side: f64) -> f64 {
        let (w, h) = (shape.width(), shape.height());
        if w > 0.6 * h || h < 8. {
            return 0.;
        }
        let [l, t, r, b] = shape.bbox.map(|v| v as usize);
        let rows = b - t;
        let k = (rows / 6).max(1);
        let center = |from: usize, to: usize| -> f64 {
            let (mut sum, mut n) = (0., 0.);
            for y in t + from..t + to {
                for x in l..r {
                    if self.labels[y * self.width + x] & !POSSIBLE == shape.label {
                        sum += (x - l) as f64;
                        n += 1.;
                    }
                }
            }
            sum / f64::max(n, 1.)
        };
        let ends = (center(0, k) + center(rows - k, rows)) / 2.;
        -side * (ends - center(rows / 2 - k, rows / 2 + k)) / h
    }
}

/// Area average of a square of black and white pixels, rounded to 8 bits
/// after each direction like the pictures the network learned from.
fn shrink(side: usize, dark: impl Fn(usize, usize) -> bool, out: &mut [f32]) {
    let spans: Vec<(usize, usize)> = (0..WINDOW)
        .map(|i| {
            let scale = side as f64 / WINDOW as f64;
            let half = 0.5 * scale.max(1.);
            let center = (i as f64 + 0.5) * scale;
            // A sample counts when its middle is in the half-open span.
            let inside = |n: usize| {
                let d = (n as f64 + 0.5 - center) / scale.max(1.);
                -0.5 < d && d <= 0.5
            };
            let from = ((center - half + 0.5).max(0.)) as usize;
            let to = ((center + half + 0.5) as usize).min(side);
            let from = (from..to).find(|n| inside(*n)).unwrap_or(from);
            let to = (from..to).rev().find(|n| inside(*n)).map_or(to, |n| n + 1);
            (from, to)
        })
        .collect();
    let mut across = vec![0f64; WINDOW * side];
    for y in 0..side {
        for (i, &(from, to)) in spans.iter().enumerate() {
            let sum = (from..to).filter(|x| dark(*x, y)).count();
            across[y * WINDOW + i] = (255. * sum as f64 / (to - from).max(1) as f64).round();
        }
    }
    for (i, &(from, to)) in spans.iter().enumerate() {
        for x in 0..WINDOW {
            let sum: f64 = (from..to).map(|y| across[y * WINDOW + x]).sum();
            out[i * WINDOW + x] = ((sum / (to - from).max(1) as f64).round() / 255.) as f32;
        }
    }
}

/// Gray samples of a page, read line by line so that a large page is never
/// held twice.
pub(crate) trait Lines {
    fn size(&self) -> [usize; 2];
    fn line(&self, y: usize, out: &mut Vec<u8>);
}

/// How many times smaller a page has to be for these limits, or 1.
pub(super) fn reduction([width, height]: [usize; 2], widest: usize, largest: usize) -> f64 {
    let area = (width as f64 * height as f64 / largest as f64).sqrt();
    (width as f64 / widest as f64).max(area).max(1.)
}

/// Makes a page `scale` times smaller by area average. Fails only when the job
/// was cancelled.
pub(super) fn reduce(
    page: &impl Lines,
    scale: f64,
    stop: Stop<'_>,
) -> Result<(Vec<u8>, [usize; 2]), String> {
    let [width, height] = page.size();
    let mut line = Vec::with_capacity(width);
    if scale <= 1. {
        let mut out = Vec::with_capacity(width * height);
        for y in 0..height {
            stop.check()?;
            page.line(y, &mut line);
            out.extend_from_slice(&line);
        }
        return Ok((out, [width, height]));
    }
    let [w, h] = [width, height].map(|n| ((n as f64 / scale).round() as usize).max(1));
    // Weights of the source samples in 1/256.
    let span = |from: usize, to: usize, i: usize| -> Vec<(usize, u32)> {
        let scale = from as f64 / to as f64;
        let (a, b) = (i as f64 * scale, ((i + 1) as f64 * scale).min(from as f64));
        (a as usize..(b.ceil() as usize).min(from))
            .map(|n| {
                let part = b.min((n + 1) as f64) - a.max(n as f64);
                (n, (part.max(0.) * 256.) as u32)
            })
            .collect()
    };
    let across: Vec<_> = (0..w).map(|x| span(width, w, x)).collect();
    let mut last = None;
    let mut row = vec![0u32; w];
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        stop.check()?;
        let mut sums = vec![0u32; w];
        let mut total = 0;
        for (n, weight) in span(height, h, y) {
            // Two lines of the small page can share one of the large page.
            if last != Some(n) {
                page.line(n, &mut line);
                for (value, span) in row.iter_mut().zip(&across) {
                    let total: u32 = span.iter().map(|s| s.1).sum();
                    let sum: u32 = span.iter().map(|s| s.1 * u32::from(line[s.0])).sum();
                    *value = (sum + total / 2) / total.max(1);
                }
                last = Some(n);
            }
            total += weight;
            for (sum, value) in sums.iter_mut().zip(&row) {
                *sum += weight * value;
            }
        }
        out.extend(
            sums.iter()
                .map(|sum| ((sum + total / 2) / total.max(1)) as u8),
        );
    }
    Ok((out, [w, h]))
}
