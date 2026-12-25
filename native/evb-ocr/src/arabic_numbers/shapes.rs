//! Connected ink shapes of a page and the windows the digit network sees.
use evb_ml::arabic_digits::{ArabicDigits, CLASSES, INPUT, WINDOW};

/// Side of the square whose mean decides what is ink.
const MEAN: usize = 51;
/// Side of a window in digit heights.
const SPAN: f64 = 2.8;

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
    width: usize,
    height: usize,
    labels: Vec<u32>,
    pub shapes: Vec<Shape>,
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

fn ink(gray: &[u8], width: usize, height: usize) -> Vec<bool> {
    let mut rows = vec![0u32; width * height];
    for (line, out) in gray.chunks_exact(width).zip(rows.chunks_exact_mut(width)) {
        running_sums(|x| u32::from(line[x]), width, |x, sum| out[x] = sum);
    }
    let mut dark = vec![false; width * height];
    let area = (MEAN * MEAN) as f64;
    for x in 0..width {
        running_sums(
            |y| rows[y * width + x],
            height,
            |y, sum| {
                let i = y * width + x;
                dark[i] = f64::from(gray[i]) < f64::from(sum) / area * 0.82 - 2.;
            },
        );
    }
    dark
}

impl Ink {
    /// Shapes from `low` to `high` pixels large, numbered from the top.
    pub fn new(gray: &[u8], width: usize, height: usize, low: f64, high: f64) -> Self {
        let dark = ink(gray, width, height);
        let mut labels = vec![0u32; width * height];
        let mut shapes = Vec::new();
        let mut stack = Vec::new();
        let mut count = 0;
        for start in 0..dark.len() {
            if !dark[start] || labels[start] != 0 {
                continue;
            }
            count += 1;
            let [x, y] = [(start % width) as i32, (start / width) as i32];
            let mut bbox = [x, y, x + 1, y + 1];
            labels[start] = count;
            stack.push(start);
            while let Some(i) = stack.pop() {
                let (x, y) = (i % width, i / width);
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
                        if dark[n] && labels[n] == 0 {
                            labels[n] = count;
                            stack.push(n);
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
        Self {
            width,
            height,
            labels,
            shapes,
        }
    }

    /// Class probabilities of a shape seen at the digit height `h`.
    pub fn classify(&self, shape: &Shape, h: f64) -> [f32; CLASSES] {
        ArabicDigits::global().classify(&self.window(shape, h))
    }

    /// Class probabilities of shapes seen at their own height.
    pub fn classify_all(&self, shapes: &[Shape]) -> Vec<[f32; CLASSES]> {
        ArabicDigits::global().classify_all(shapes.len(), |i| {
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
            self.labels[y as usize * self.width + x as usize]
        };
        let mut window = [0f32; INPUT];
        let (page, alone) = window.split_at_mut(WINDOW * WINDOW);
        shrink(side, |x, y| label(x, y) != 0, page);
        shrink(side, |x, y| label(x, y) == shape.label, alone);
        window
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
                    if self.labels[y * self.width + x] == shape.label {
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

/// Makes a page smaller when it is wider than `most`, by area average.
pub(super) fn reduce(
    gray: Vec<u8>,
    width: usize,
    height: usize,
    most: usize,
) -> (Vec<u8>, usize, usize) {
    if width <= most {
        return (gray, width, height);
    }
    let (w, h) = (most, (height * most).div_ceil(width).max(1));
    let spans = |from: usize, to: usize| -> Vec<Vec<(usize, u32)>> {
        // Weights of the source samples in 1/256.
        let scale = from as f64 / to as f64;
        (0..to)
            .map(|i| {
                let (a, b) = (i as f64 * scale, ((i + 1) as f64 * scale).min(from as f64));
                (a as usize..(b.ceil() as usize).min(from))
                    .map(|n| {
                        let part = b.min((n + 1) as f64) - a.max(n as f64);
                        (n, (part.max(0.) * 256.) as u32)
                    })
                    .collect()
            })
            .collect()
    };
    let average = |span: &[(usize, u32)], at: &dyn Fn(usize) -> u8| -> u8 {
        let total: u32 = span.iter().map(|s| s.1).sum();
        let sum: u32 = span.iter().map(|s| s.1 * u32::from(at(s.0))).sum();
        ((sum + total / 2) / total.max(1)) as u8
    };
    let across = spans(width, w);
    let mut rows = Vec::with_capacity(w * height);
    for line in gray.chunks_exact(width) {
        rows.extend(across.iter().map(|span| average(span, &|x| line[x])));
    }
    let mut out = Vec::with_capacity(w * h);
    for span in spans(height, h) {
        for x in 0..w {
            out.push(average(&span, &|y| rows[y * w + x]));
        }
    }
    (out, w, h)
}
