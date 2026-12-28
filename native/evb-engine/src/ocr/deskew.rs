//! Deskew the recognition raster, leaving the source PDF untouched.
use super::raster::{OcrRaster, Pixels};
use evb_ocr_policy::raster::compose;
use evb_pdf_page_ops::ocr_job::{OCR_MAX_RASTER_DIMENSION_PX, OCR_MAX_RASTER_PIXELS};

impl OcrRaster {
    pub(super) fn straighten(
        &mut self,
        sideways: bool,
        stopped: impl Fn() -> bool,
    ) -> Result<(), String> {
        let (w, h) = (self.width, self.height);
        let n = self.pixels.channels();
        let src = self.pixels.as_slice();
        let (sw, sh) = if sideways { (h, w) } else { (w, h) };
        let Some(angle) = angle(sw, sh, |x, y| {
            let (x, y) = if sideways { (w - 1 - y, x) } else { (x, y) };
            let i = (y * w + x) * n;
            if n == 1 {
                src[i]
            } else {
                src[i].max(src[i + 1]).max(src[i + 2])
            }
        }) else {
            return Ok(());
        };
        // Enclose all four corners. At the render limit leave the original
        // alone instead of clipping words or silently reducing resolution.
        let (s, c) = angle.to_radians().sin_cos();
        let dw = (w as f64 * c + h as f64 * s.abs()).ceil() as usize;
        let dh = (h as f64 * c + w as f64 * s.abs()).ceil() as usize;
        let cap = if cfg!(target_family = "wasm") {
            20_000_000
        } else {
            OCR_MAX_RASTER_PIXELS as usize
        };
        if dw.max(dh) > OCR_MAX_RASTER_DIMENSION_PX as usize || dw * dh > cap {
            return Ok(());
        }
        let tx = (w as f64 - c * dw as f64 + s * dh as f64) * 0.5;
        let ty = (h as f64 - s * dw as f64 - c * dh as f64) * 0.5;
        let map = [c, s, -s, c, tx, ty];
        let mut dst = Vec::new();
        if dst.try_reserve_exact(dw * dh * n).is_err() {
            return Ok(());
        }
        // Only interpolate the ink rectangle. Project both ends of each
        // nonwhite row, including faint marks the angle sampler never saw.
        let (mut left, mut top, mut right, mut bottom) = (dw, dh, 0, 0);
        for (y, row) in src.chunks_exact(w * n).enumerate() {
            let Some(first) = row.iter().position(|&v| v != 255) else {
                continue;
            };
            let last = row.iter().rposition(|&v| v != 255).unwrap();
            for x in [first / n, last / n] {
                let (u, v) = (x as f64 + 0.5 - tx, y as f64 + 0.5 - ty);
                let (dx, dy) = (c * u + s * v, c * v - s * u);
                left = left.min((dx - 2.) as usize);
                top = top.min((dy - 2.) as usize);
                right = right.max((dx + 2.).ceil() as usize);
                bottom = bottom.max((dy + 2.).ceil() as usize);
            }
        }
        dst.resize(dw * dh * n, 255);
        for y in top..bottom.min(dh) {
            if stopped() {
                return Err("the job was cancelled".into());
            }
            let v = y as f64 + 0.5;
            let ox = tx - s * v - 0.5;
            let oy = ty + c * v - 0.5;
            for x in left..right.min(dw) {
                let u = x as f64 + 0.5;
                let px = ox + c * u;
                let py = oy + s * u;
                if px < -0.5 || py < -0.5 || px >= w as f64 - 0.5 || py >= h as f64 - 0.5 {
                    continue;
                }
                let ix = (px as usize).min(w - 2);
                let iy = (py as usize).min(h - 2);
                let i = (iy * w + ix) * n;
                let fx = (px - ix as f64).clamp(0., 1.);
                let fy = (py - iy as f64).clamp(0., 1.);
                let sample = |j: usize| f64::from(src[j]) * (1. - fx) + f64::from(src[j + n]) * fx;
                let out = (y * dw + x) * n;
                for k in 0..n {
                    dst[out + k] =
                        (sample(i + k) * (1. - fy) + sample(i + k + w * n) * fy + 0.5) as u8;
                }
            }
        }
        self.pixels = if n == 1 {
            Pixels::Gray(dst)
        } else {
            Pixels::Rgb(dst)
        };
        self.rendered_width_px.get_or_insert(w as f64);
        self.rendered_height_px.get_or_insert(h as f64);
        self.preprocess_inverse = Some(
            self.preprocess_inverse
                .map_or(map, |prior| compose(prior, map)),
        );
        self.width = dw;
        self.height = dh;
        Ok(())
    }
}

// Fit one slope to the entire page. Only small dark strokes count, so a
// frame or a stripe of shadow cannot determine the reading angle.
fn angle(width: usize, height: usize, level: impl Fn(usize, usize) -> u8) -> Option<f64> {
    let step = width.max(height).div_ceil(720).max(1);
    let (w, h) = (width / step, height / step);
    if w.min(h) < 96 {
        return None;
    }
    let mut points = Vec::new();
    let mut row = vec![0u8; w];

    for y in 0..h {
        for (x, px) in row.iter_mut().enumerate() {
            *px = level(x * step, y * step);
        }
        let radius = w / 64;
        for x in radius..w - radius {
            let paper = row[x - radius].min(row[x + radius]);
            if paper > 100 && row[x] <= paper - 24 {
                points.push((x as i32, y as i32));
            }
        }
    }
    let n = points.len();
    if n < 250 || n > w * h / 7 {
        return None;
    }
    let mut histogram = vec![0usize; h + w];
    let mut score = |degrees: f64| {
        let slope = (degrees.to_radians().tan() * 65536.).round() as i32;
        histogram.fill(0);
        for &(x, y) in &points {
            histogram[(y + w as i32 / 2 - ((x * slope + 32768) >> 16)) as usize] += 1;
        }
        histogram.iter().map(|&v| v * v).sum::<usize>()
    };
    let base = score(0.);
    let (mut best, mut peak) = (0., base);
    for a in -15..=15 {
        let q = score(f64::from(a));
        if q > peak {
            best = f64::from(a);
            peak = q;
        }
    }
    // Leave small slopes alone. On mildly skewed stock pages the original
    // raster already reads well and interpolation can cost characters.
    if best.abs() < 2. || peak * 4 < base * 5 {
        return None;
    }
    let coarse = best;
    for a in -9..=9 {
        let deg = coarse + f64::from(a) / 10.;
        let q = score(deg);
        if q > peak {
            best = deg;
            peak = q;
        }
    }
    score(best);
    let mut lines = 0;
    let mut support = 0;
    for band in histogram.split(|&z| z < w / 60) {
        if band.len() >= 2 && band.iter().any(|&z| z >= w / 20) {
            lines += 1;
            support += band.iter().sum::<usize>();
        }
    }
    (best.abs() >= 2.5 && lines >= 3 && support * 3 >= n * 2).then_some(best)
}
