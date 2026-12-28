//! Deskew the recognition raster, leaving the source PDF untouched.
use super::raster::{OcrRaster, Pixels};
use evb_ocr_policy::raster::compose;
use evb_pdf_page_ops::ocr_job::{OCR_MAX_RASTER_DIMENSION_PX, OCR_MAX_RASTER_PIXELS};

impl OcrRaster {
    pub(super) fn straightened(
        &self,
        budget: u64,
        stopped: impl Fn() -> bool,
    ) -> Result<Option<Self>, String> {
        let (w, h) = (self.width, self.height);
        let n = self.pixels.channels();
        let src = self.pixels.as_slice();
        let Some(angle) = angle(w, h, |x, y| {
            let i = (y * w + x) * n;
            if n == 1 {
                src[i]
            } else {
                src[i].min(src[i + 1]).min(src[i + 2])
            }
        }) else {
            return Ok(None);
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
        if dw.max(dh) > OCR_MAX_RASTER_DIMENSION_PX as usize
            || dw * dh > cap
            || (src.len() + dw * dh * n) as u64 > budget
        {
            return Ok(None);
        }
        let tx = (w as f64 - c * dw as f64 + s * dh as f64) * 0.5;
        let ty = (h as f64 - s * dw as f64 - c * dh as f64) * 0.5;
        let map = [c, s, -s, c, tx, ty];
        let mut dst = Vec::new();
        if dst.try_reserve_exact(dw * dh * n).is_err() {
            return Ok(None);
        }
        // Only interpolate the ink rectangle. Project both ends of each
        // nonwhite row, including faint marks the angle sampler never saw.
        let (mut left, mut top, mut right, mut bottom) = (dw, dh, 0, 0);
        for (y, row) in src.chunks_exact(w * n).enumerate() {
            if stopped() {
                return Err("the job was cancelled".into());
            }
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
        Ok(Some(Self {
            pixels: if n == 1 {
                Pixels::Gray(dst)
            } else {
                Pixels::Rgb(dst)
            },
            width: dw,
            height: dh,
            rendered_width_px: Some(self.rendered_width_px.unwrap_or(w as f64)),
            rendered_height_px: Some(self.rendered_height_px.unwrap_or(h as f64)),
            preprocess_inverse: Some(
                self.preprocess_inverse
                    .map_or(map, |prior| compose(prior, map)),
            ),
            diagnostic: self.diagnostic.clone(),
        }))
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
    let mut gray = vec![0u8; w * h];

    for (y, row) in gray.chunks_exact_mut(w).enumerate() {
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
    let (best, lines) = fit(&points, w, h, true)?;
    if best.abs() < 2.5 || lines < 3 {
        return None;
    }
    // Require independent one-degree votes from the two halves of the ink.
    let glyph = evb_scan_cleanup::deskew::print_samples(w, h, gray)?;
    points.retain(|&(x, y)| glyph.get(x as usize, y as usize));
    let (left, right) = points
        .iter()
        .fold((w as i32, 0), |(l, r), &(x, _)| (l.min(x), r.max(x)));
    let (a, b): (Vec<_>, Vec<_>) = points
        .into_iter()
        .partition(|&(x, _)| x < (left + right) / 2);
    let (left, _) = fit(&a, w, h, false)?;
    let (right, _) = fit(&b, w, h, false)?;
    ((left - right).abs() <= 1. && (left - best).abs() <= 1. && (right - best).abs() <= 1.)
        .then_some(best)
}

fn fit(points: &[(i32, i32)], w: usize, h: usize, refine: bool) -> Option<(f64, usize)> {
    let mut histogram = vec![0usize; h + w];
    let mut score = |degrees: f64| {
        let slope = (degrees.to_radians().tan() * 65536.).round() as i32;
        histogram.fill(0);
        for &(x, y) in points {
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
    if refine && (best.abs() < 2. || peak * 4 < base * 5) {
        return None;
    }
    if refine {
        let coarse = best;
        for a in -9..=9 {
            let deg = coarse + f64::from(a) / 10.;
            let q = score(deg);
            if q > peak {
                best = deg;
                peak = q;
            }
        }
    }
    score(best);
    let span = if refine { w } else { w / 2 };
    let mut lines = 0;
    let mut support = 0;
    // A sampled dash can straddle four rows. Require a taller body on
    // the full page. A regional vote uses only the remaining glyph cores.
    let min_height = if refine { 5 } else { 2 };
    for band in histogram.split(|&z| z < (span / 60).max(1)) {
        if band.len() >= min_height && band.iter().any(|&z| z >= span / 20) {
            lines += 1;
            support += band.iter().sum::<usize>();
        }
    }
    let enough = if refine {
        support * 3 >= points.len() * 2
    } else {
        support * 2 >= points.len()
    };
    (lines >= 2 && enough).then_some((best, lines))
}

#[test]
fn dashed_guides_do_not_rotate_upright_labels() {
    let mut pixels = vec![255; 540 * 720 * 3];
    for y in [150, 320, 490] {
        for x in 10..530 {
            if x % 24 < 5 {
                let top = y + (x as f64 * 7_f64.to_radians().tan()).round() as usize;
                for row in top..top + 3 {
                    let i = (row * 540 + x) * 3;
                    pixels[i..i + 3].fill(0);
                }
            }
        }
    }
    // An upright red L beside each guide.
    for top in [100, 270, 440] {
        for y in top..top + 10 {
            for x in 40..if y == top + 9 { 47 } else { 42 } {
                let i = (y * 540 + x) * 3;
                pixels[i + 1..i + 3].fill(0);
            }
        }
    }
    let page = OcrRaster::from_rgb(540, 720, pixels);
    assert!(page.straightened(u64::MAX, || false).unwrap().is_none());
}

#[test]
fn coloured_print_needs_agreeing_baselines_and_room_for_both_images() {
    let page = |left_slope: f64, legend: bool| {
        let mut pixels = vec![255; 540 * 720 * 3];
        for line in 0..10 {
            for x in (20..520).step_by(18) {
                // An upright one-line legend beside a sloping table of symbols.
                if legend && x >= 270 && line != 0 {
                    continue;
                }
                let slope = if x < 270 {
                    left_slope
                } else if legend {
                    0.
                } else {
                    7.
                };
                let top = 60 + 50 * line + (x as f64 * slope.to_radians().tan()).round() as usize;
                // Red capital H, with space between adjacent letters.
                for dy in 0..12 {
                    for dx in 0..7 {
                        if !(2..5).contains(&dx) || (5..7).contains(&dy) {
                            let i = ((top + dy) * 540 + x + dx) * 3;
                            pixels[i + 1..i + 3].fill(0);
                        }
                    }
                }
            }
        }
        OcrRaster::from_rgb(540, 720, pixels)
    };
    assert!(page(0., false)
        .straightened(u64::MAX, || false)
        .unwrap()
        .is_none());
    assert!(
        page(7., true)
            .straightened(u64::MAX, || false)
            .unwrap()
            .is_none(),
        "the upright legend must stay upright"
    );
    let tilted = page(7., false);
    let bytes = tilted.pixels.as_slice().len() as u64;
    assert!(tilted.straightened(2 * bytes, || false).unwrap().is_none());
    assert!(tilted.straightened(3 * bytes, || true).is_err());
    let corrected = tilted.straightened(3 * bytes, || false).unwrap().unwrap();
    let inverse = corrected.preprocess_inverse.unwrap();
    assert!((inverse[1].atan2(inverse[0]).to_degrees() - 7.).abs() < 0.5);
}
