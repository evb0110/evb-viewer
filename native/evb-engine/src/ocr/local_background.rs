//! Selective local-background normalization for OCR on pages whose global
//! Otsu threshold fails due to uneven lighting (shadows), translucent colour
//! stamps over text, or small solid dark/colour stamps beside faint text.
//!
//! Straight, evenly lit pages exit after a fast zero-allocation strided probe
//! with no image work and bit-identical recognition.
use super::raster::{OcrRaster, Pixels};
use std::collections::VecDeque;

/// Matches `OcrRaster::deskewed`'s 64 MP cap so large scans stay memory-bounded.
const MAX_LOCAL_BG_PIXELS: usize = 64_000_000;
const MIN_LOCAL_BG_DIM: usize = 32;
/// Longest side of the morphological background grid (~400 KB/channel max).
const MAX_BG_GRID_DIM: usize = 640;

const TILE_GRID: usize = 16;
const TILE_COUNT: usize = TILE_GRID * TILE_GRID;
const TILE_BINS: usize = 64;

/// Exact port of `evb_ocr_inference::layout::otsu_stats` so our trigger sees
/// the same global threshold that `otsu_page` selects.
fn otsu_stats(hist: &[i32; 256]) -> (i32, i32, i32) {
    let mut h_tot = 0i32;
    let mut mu_total = 0f64;
    for (i, &c) in hist.iter().enumerate() {
        h_tot += c;
        mu_total += i as f64 * c as f64;
    }
    let (mut best_t, mut best_omega_0, mut best_sig) = (-1i32, 0i32, 0f64);
    let (mut omega_0, mut mu_t) = (0i32, 0f64);
    for (t, &count) in hist.iter().enumerate().take(255) {
        omega_0 += count;
        mu_t += t as f64 * count as f64;
        if omega_0 == 0 {
            continue;
        }
        let omega_1 = h_tot - omega_0;
        if omega_1 == 0 {
            break;
        }
        let mu_0 = mu_t / omega_0 as f64;
        let mu_1 = (mu_total - mu_t) / omega_1 as f64;
        let mut sig = mu_1 - mu_0;
        sig *= sig * omega_0 as f64 * omega_1 as f64;
        if best_t < 0 || sig > best_sig {
            best_sig = sig;
            best_t = t as i32;
            best_omega_0 = omega_0;
        }
    }
    (best_t, h_tot, best_omega_0)
}

/// Exact port of `evb_ocr_inference::layout::otsu_threshold_hist`.
fn otsu_threshold_hist(hists: &[[i32; 256]]) -> [(i32, i32); 3] {
    let mut out = [(-1i32, -1i32); 3];
    let (mut best_hi_value, mut best_hi_index, mut any_good, mut best_hi_dist) =
        (1i32, 0usize, false, 0f64);
    for (ch, hist) in hists.iter().enumerate().take(3) {
        let (t, h, omega0) = otsu_stats(hist);
        if omega0 == 0 || omega0 == h {
            continue;
        }
        let hi_value = i32::from((omega0 as f64) < h as f64 * 0.5);
        out[ch].0 = t;
        if omega0 as f64 > h as f64 * 0.75 {
            any_good = true;
            out[ch].1 = 0;
        } else if (omega0 as f64) < h as f64 * 0.25 {
            any_good = true;
            out[ch].1 = 1;
        } else {
            let dist = if hi_value != 0 {
                (h - omega0) as f64
            } else {
                omega0 as f64
            };
            if dist > best_hi_dist {
                best_hi_dist = dist;
                best_hi_value = hi_value;
                best_hi_index = ch;
            }
        }
    }
    if !any_good && !hists.is_empty() {
        out[best_hi_index].1 = best_hi_value;
    }
    out
}

fn tile_percentile(bins: &[u16; TILE_BINS], total: u32, rank: u32) -> u8 {
    let mut acc = 0u32;
    for (b, &c) in bins.iter().enumerate() {
        acc += u32::from(c);
        if acc > rank {
            return (b * 4 + 2).min(255) as u8;
        }
    }
    let _ = total;
    255
}

/// Checks whether a channel histogram restricted above `t1` has a genuine
/// bimodal faint-ink population (not monotonic noise/paper grain).
/// Returns `Some((t2, mu_low, mu_high))` when a clear faint-ink mode exists.
fn detect_upper_faint_mode(hist: &[i32; 256], t1: i32, total: i64) -> Option<(i32, f64, f64)> {
    if !(0..230).contains(&t1) || total <= 0 {
        return None;
    }
    let t1_u = t1 as usize;
    let dark_count: i64 = hist[..=t1_u].iter().map(|&c| i64::from(c)).sum();
    if dark_count == 0 || dark_count * 100 > total * 15 {
        return None;
    }
    let mut upper = [0i32; 256];
    upper[(t1_u + 1)..].copy_from_slice(&hist[(t1_u + 1)..]);
    let (t2, upper_tot, upper_omega0) = otsu_stats(&upper);
    if t2 <= t1 + 16 || upper_omega0 <= 0 || upper_omega0 >= upper_tot {
        return None;
    }
    let t2_u = t2 as usize;
    if i64::from(upper_omega0) * 1000 < total * 2
        || i64::from(upper_omega0) * 100 > i64::from(upper_tot) * 18
    {
        return None;
    }
    let mut sum_low = 0f64;
    let mut cnt_low = 0i64;
    for (v, &c) in upper.iter().enumerate().take(t2_u + 1).skip(t1_u + 1) {
        sum_low += v as f64 * f64::from(c);
        cnt_low += i64::from(c);
    }
    let mut sum_high = 0f64;
    let mut cnt_high = 0i64;
    for (v, &c) in upper.iter().enumerate().skip(t2_u + 1) {
        sum_high += v as f64 * f64::from(c);
        cnt_high += i64::from(c);
    }
    if cnt_low <= 0 || cnt_high <= 0 {
        return None;
    }
    let mu_low = sum_low / cnt_low as f64;
    let mu_high = sum_high / cnt_high as f64;
    if mu_high < 180.0 || mu_high - mu_low < 16.0 || mu_low < f64::from(t1) + 16.0 {
        return None;
    }

    // Reject unimodal clipped Gaussian noise / paper grain where the histogram
    // rises monotonically toward paper white with no valley between `mu_low`
    // and `mu_high`. Measure the valley at the midpoint rather than `t2`, since
    // `otsu_stats` places `t2` at the left edge of a zero-count plateau.
    let mid = ((mu_low + mu_high) * 0.5).round().clamp(0.0, 255.0) as usize;
    let win3 = |center: usize| -> i64 {
        let lo = center.saturating_sub(1).max(t1_u + 1);
        let hi = (center + 1).min(255);
        upper[lo..=hi].iter().map(|&c| i64::from(c)).sum()
    };
    let valley = win3(mid);
    let peak_end = mid.saturating_sub(2);
    if peak_end <= t1_u + 1 {
        return None;
    }
    let mut peak_low = 0i64;
    for center in (t1_u + 1)..=peak_end {
        peak_low = peak_low.max(win3(center));
    }
    if peak_low == 0 || valley * 2 > peak_low {
        return None;
    }
    Some((mid as i32, mu_low, mu_high))
}

/// Fast zero-allocation strided probe deciding whether global Otsu is likely
/// defeated by uneven light, a colour stamp over text, or a small solid dark
/// area masking faint text.
pub(crate) fn needs_local_background(raster: &OcrRaster) -> bool {
    let (width, height) = (raster.width, raster.height);
    if width < MIN_LOCAL_BG_DIM
        || height < MIN_LOCAL_BG_DIM
        || width.saturating_mul(height) > MAX_LOCAL_BG_PIXELS
    {
        return false;
    }
    let channels = raster.pixels.channels();
    let src = raster.pixels.as_slice();
    if src.len() != width * height * channels {
        return false;
    }

    let step_x = (width / 160).max(1);
    let step_y = (height / 160).max(1);
    let mut hists = [[0i32; 256]; 3];
    let mut tile_counts = [0u32; TILE_COUNT];
    let mut non_binary = false;

    for y in (0..height).step_by(step_y) {
        let ty = ((y * TILE_GRID) / height).min(TILE_GRID - 1);
        let row_base = y * width * channels;
        for x in (0..width).step_by(step_x) {
            let tx = ((x * TILE_GRID) / width).min(TILE_GRID - 1);
            let ti = ty * TILE_GRID + tx;
            tile_counts[ti] += 1;
            let idx = row_base + x * channels;
            for ch in 0..channels {
                let v = src[idx + ch];
                non_binary |= v != 0 && v != 255;
                hists[ch][usize::from(v)] += 1;
            }
        }
    }
    if !non_binary {
        return false;
    }

    let total_samples: i64 = tile_counts.iter().map(|&c| i64::from(c)).sum();
    if total_samples < 256 {
        return false;
    }
    let thresholds = otsu_threshold_hist(&hists[..channels]);

    let mut tile_bins = [[0u16; TILE_BINS]; TILE_COUNT];
    for ch in 0..channels {
        let (t_otsu, hi_value) = thresholds[ch];
        if hi_value < 0 || t_otsu < 0 {
            continue;
        }
        for bins in &mut tile_bins {
            bins.fill(0);
        }
        for y in (0..height).step_by(step_y) {
            let ty = ((y * TILE_GRID) / height).min(TILE_GRID - 1);
            let row_base = y * width * channels;
            for x in (0..width).step_by(step_x) {
                let tx = ((x * TILE_GRID) / width).min(TILE_GRID - 1);
                let ti = ty * TILE_GRID + tx;
                let v = src[row_base + x * channels + ch];
                tile_bins[ti][usize::from(v >> 2)] =
                    tile_bins[ti][usize::from(v >> 2)].saturating_add(1);
            }
        }

        let t_u8 = t_otsu.clamp(0, 255) as u8;
        let dark_bin_limit = usize::from(t_u8 >> 2);

        let mut bgs = [0u8; TILE_COUNT];
        let mut valid_tiles = 0usize;
        let mut dark_bg_tiles = 0usize;
        let mut light_bg_tiles = 0usize;
        let mut erased_ink_tiles = 0usize;
        let mut faint_only_tiles = 0usize;

        for (ti, &count) in tile_counts.iter().enumerate() {
            if count < 16 {
                continue;
            }
            let bins = &tile_bins[ti];
            // Tile median tracks paper/shadow/stamp background without being
            // pulled by text strokes (5-20% ink) or missing narrow stamp bands.
            let bg = tile_percentile(bins, count, count / 2);
            let ink = tile_percentile(bins, count, (count / 50).max(1));
            bgs[valid_tiles] = bg;
            valid_tiles += 1;

            if i32::from(bg) <= t_otsu + 12 {
                dark_bg_tiles += 1;
            } else {
                light_bg_tiles += 1;
            }
            if hi_value == 1 && bg.saturating_sub(ink) >= 18 && i32::from(ink) > t_otsu + 4 {
                erased_ink_tiles += 1;
            }

            if hi_value == 1 {
                let tile_dark: u32 = bins[..=dark_bin_limit].iter().map(|&c| u32::from(c)).sum();
                if tile_dark * 100 < count
                    && bg >= 180
                    && i32::from(ink) > t_otsu + 8
                    && bg.saturating_sub(ink) >= 16
                {
                    faint_only_tiles += 1;
                }
            }
        }
        if valid_tiles < 16 {
            continue;
        }
        let bgs = &mut bgs[..valid_tiles];
        bgs.sort_unstable();
        let bg_hi = bgs[(valid_tiles * 90) / 100];
        let bg_lo = bgs[3.min(valid_tiles - 1)];

        // Require genuinely light paper (`bg_hi >= 120` at tile median) so
        // dark-background pages with white text are never misclassified.
        if bg_hi < 120 {
            continue;
        }

        // Trigger 1: Uneven illumination or solid colour stamp over text that
        // pushes background tiles onto/below global Otsu (including >=50%
        // shadows that flip Otsu's `hi_value` polarity) or leaves ink above it.
        if bg_hi.saturating_sub(bg_lo) >= 24 {
            let split_paper = dark_bg_tiles >= 4 && light_bg_tiles >= 4;
            let hurt_light_paper = hi_value == 1 && (dark_bg_tiles + erased_ink_tiles) >= 4;
            if split_paper || hurt_light_paper {
                return true;
            }
        }

        // Trigger 2: Global Otsu is dominated by a small solid dark/colour area
        // while other tiles carry standalone faint ink above `t_otsu`.
        if hi_value == 1
            && faint_only_tiles >= 8
            && detect_upper_faint_mode(&hists[ch], t_otsu, total_samples).is_some()
        {
            return true;
        }
    }

    false
}

/// Sliding-window 1D maximum (`dilate = true`) or minimum (`dilate = false`)
/// with radius `r` in O(len) time using a reusable monotone deque.
fn morph_1d(
    src: &[u8],
    dst: &mut [u8],
    radius: usize,
    dilate: bool,
    deque: &mut VecDeque<(usize, u8)>,
) {
    let n = src.len();
    if n == 0 {
        return;
    }
    if radius == 0 {
        dst.copy_from_slice(src);
        return;
    }
    deque.clear();
    let mut pushed = 0usize;
    for (i, out) in dst.iter_mut().enumerate() {
        let win_end = (i + radius).min(n - 1);
        while pushed <= win_end {
            let v = src[pushed];
            while let Some(&(_, back_v)) = deque.back() {
                if (dilate && back_v <= v) || (!dilate && back_v >= v) {
                    deque.pop_back();
                } else {
                    break;
                }
            }
            deque.push_back((pushed, v));
            pushed += 1;
        }
        let win_start = i.saturating_sub(radius);
        while let Some(&(front_i, _)) = deque.front() {
            if front_i < win_start {
                deque.pop_front();
            } else {
                break;
            }
        }
        *out = deque.front().map_or(src[i], |&(_, v)| v);
    }
}

/// Separable 2D morphological closing (`erode(dilate(grid))`) in-place.
/// Eroding by one extra grid cell beyond the dilation radius ensures any
/// downsampled cell straddling a sharp shadow or colour-stamp edge takes the
/// darker background value instead of bleeding bright paper across the edge
/// and creating a dark strike-through line on text crossing the boundary.
fn morphological_close(grid: &mut [u8], w: usize, h: usize, rx: usize, ry: usize) {
    let mut scratch = vec![0u8; w * h];
    let mut col_in = vec![0u8; h];
    let mut col_out = vec![0u8; h];
    let erode_rx = (rx + 1).min((w / 4).max(1));
    let erode_ry = (ry + 1).min((h / 4).max(1));
    let mut deque = VecDeque::with_capacity((erode_rx.max(erode_ry) * 2) + 2);

    for (dilate, pass_rx, pass_ry) in [(true, rx, ry), (false, erode_rx, erode_ry)] {
        for y in 0..h {
            let row = y * w;
            morph_1d(
                &grid[row..row + w],
                &mut scratch[row..row + w],
                pass_rx,
                dilate,
                &mut deque,
            );
        }
        for x in 0..w {
            for y in 0..h {
                col_in[y] = scratch[y * w + x];
            }
            morph_1d(&col_in, &mut col_out, pass_ry, dilate, &mut deque);
            for y in 0..h {
                grid[y * w + x] = col_out[y];
            }
        }
    }
}

/// Stage 2: when a normalized grayscale page still has a small dark outlier
/// population (e.g. a thin stamp rim or bold heading) masking standalone faint
/// text above Otsu `t1`, stretch the faint-text-to-paper range into `[0..255]`
/// while preserving smooth grayscale anti-aliasing.
fn stretch_masked_faint_ink(width: usize, height: usize, out: &mut [u8]) {
    let mut hist = [0i32; 256];
    for &v in out.iter() {
        hist[usize::from(v)] += 1;
    }
    let (t1, hi1) = otsu_threshold_hist(&[hist])[0];
    if hi1 != 1 || t1 < 0 {
        return;
    }
    let total = (width * height) as i64;
    let Some((t2, mu_low, mu_high)) = detect_upper_faint_mode(&hist, t1, total) else {
        return;
    };
    if mu_high < 215.0 {
        return;
    }
    let t1_u8 = t1.clamp(0, 255) as u8;
    let t2_u8 = t2.clamp(0, 255) as u8;

    // Anti-aliasing fringe guard: genuine faint text sits far from `<= t1`
    // dark strokes, whereas anti-aliased edges of crisp black text sit within
    // 1-2 px of a `<= t1` pixel.
    let mut checked = 0i64;
    let mut isolated = 0i64;
    let mut sampled_total = 0i64;
    for y in (2..height.saturating_sub(2)).step_by(2) {
        let row = y * width;
        for x in (2..width.saturating_sub(2)).step_by(2) {
            sampled_total += 1;
            let v = out[row + x];
            if v <= t1_u8 || v > t2_u8 {
                continue;
            }
            checked += 1;
            let near_dark = out[row + x - 1] <= t1_u8
                || out[row + x + 1] <= t1_u8
                || out[row + x - 2] <= t1_u8
                || out[row + x + 2] <= t1_u8
                || out[(y - 1) * width + x] <= t1_u8
                || out[(y + 1) * width + x] <= t1_u8
                || out[(y - 2) * width + x] <= t1_u8
                || out[(y + 2) * width + x] <= t1_u8;
            if !near_dark {
                isolated += 1;
            }
        }
    }
    if checked == 0 || isolated * 2 < checked || isolated * 1000 < sampled_total * 2 {
        return;
    }

    let span = mu_high - mu_low;
    let black_pt = (mu_low - 0.35 * span).max(0.0);
    let white_pt = mu_high.min(255.0);
    let denom = (white_pt - black_pt).max(1.0);
    let mut lut = [0u8; 256];
    for (v, entry) in lut.iter_mut().enumerate() {
        *entry = (((v as f64 - black_pt) * 255.0 / denom)
            .round()
            .clamp(0.0, 255.0)) as u8;
    }
    for px in out.iter_mut() {
        *px = lut[usize::from(*px)];
    }
}

/// Builds a locally background-normalized grayscale copy of `raster` that
/// removes uneven shadows and translucent colour stamps while preserving
/// exact pixel geometry (`rendered_*_px` and `preprocess_inverse`).
pub(crate) fn normalize_local_background(raster: &OcrRaster, dpi: f64) -> Option<OcrRaster> {
    let (width, height) = (raster.width, raster.height);
    if width < MIN_LOCAL_BG_DIM
        || height < MIN_LOCAL_BG_DIM
        || width.saturating_mul(height) > MAX_LOCAL_BG_PIXELS
    {
        return None;
    }
    let channels = raster.pixels.channels();
    let src = raster.pixels.as_slice();
    if src.len() != width * height * channels {
        return None;
    }

    let max_dim = width.max(height);
    let (bw, bh) = if max_dim <= MAX_BG_GRID_DIM {
        (width, height)
    } else {
        let scale = MAX_BG_GRID_DIM as f64 / max_dim as f64;
        (
            ((width as f64 * scale).round() as usize).max(16),
            ((height as f64 * scale).round() as usize).max(16),
        )
    };

    let eff_dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi.clamp(72.0, 1200.0)
    } else {
        200.0
    };
    let r_full = (eff_dpi * 0.065).max(6.0);
    let rx = ((r_full * bw as f64 / width as f64).round() as usize)
        .clamp(3, 18)
        .min((bw / 4).max(1));
    let ry = ((r_full * bh as f64 / height as f64).round() as usize)
        .clamp(3, 18)
        .min((bh / 4).max(1));

    // Downsample each channel by area box average, then close to estimate
    // local background without halos across sharp shadow or colour-stamp edges.
    let mut bg_grids = vec![vec![0u8; bw * bh]; channels];
    for gy in 0..bh {
        let y0 = gy * height / bh;
        let y1 = ((gy + 1) * height / bh).max(y0 + 1).min(height);
        for gx in 0..bw {
            let x0 = gx * width / bw;
            let x1 = ((gx + 1) * width / bw).max(x0 + 1).min(width);
            let area = ((y1 - y0) * (x1 - x0)) as u32;
            let mut sums = [0u32; 3];
            for y in y0..y1 {
                let row = y * width * channels;
                for x in x0..x1 {
                    let idx = row + x * channels;
                    for ch in 0..channels {
                        sums[ch] += u32::from(src[idx + ch]);
                    }
                }
            }
            let cell = gy * bw + gx;
            for ch in 0..channels {
                bg_grids[ch][cell] = ((sums[ch] + area / 2) / area) as u8;
            }
        }
    }
    for grid in &mut bg_grids {
        morphological_close(grid, bw, bh, rx, ry);
    }

    // Precompute horizontal bilinear interpolation weights in 8-bit fixed point.
    let max_bx = bw - 1;
    let max_by = bh - 1;
    let x_lut: Vec<(usize, usize, u32)> = (0..width)
        .map(|x| {
            let u = (((x as f64 + 0.5) * bw as f64) / width as f64 - 0.5).clamp(0.0, max_bx as f64);
            let x0 = u.floor() as usize;
            let x1 = (x0 + 1).min(max_bx);
            let fx = ((u - x0 as f64) * 256.0).round() as u32;
            (x0, x1, fx)
        })
        .collect();

    let mut out = vec![255u8; width * height];
    for y in 0..height {
        let v = (((y as f64 + 0.5) * bh as f64) / height as f64 - 0.5).clamp(0.0, max_by as f64);
        let y0 = v.floor() as usize;
        let y1 = (y0 + 1).min(max_by);
        let fy = ((v - y0 as f64) * 256.0).round() as u32;
        let inv_fy = 256 - fy;
        let bg_r0 = y0 * bw;
        let bg_r1 = y1 * bw;
        let src_row = y * width * channels;
        let dst_row = y * width;

        for (x, &(x0, x1, fx)) in x_lut.iter().enumerate() {
            let inv_fx = 256 - fx;
            let src_idx = src_row + x * channels;
            let mut best = 255u8;
            for (ch, grid) in bg_grids.iter().enumerate() {
                let b00 = u32::from(grid[bg_r0 + x0]);
                let b10 = u32::from(grid[bg_r0 + x1]);
                let b01 = u32::from(grid[bg_r1 + x0]);
                let b11 = u32::from(grid[bg_r1 + x1]);
                let sv = i32::from(src[src_idx + ch]);
                let b_min = b00.min(b10).min(b01).min(b11) as i32;
                let b_max = b00.max(b10).max(b01).max(b11) as i32;
                let bg = if b_max - b_min >= 24 {
                    // Across a sharp shadow or colour-stamp step edge, avoid
                    // blending the two background levels into a false dark bar.
                    if sv <= b_min + 8 {
                        b_min
                    } else {
                        b_max
                    }
                } else {
                    let top = b00 * inv_fx + b10 * fx;
                    let bot = b01 * inv_fx + b11 * fx;
                    ((top * inv_fy + bot * fy + 32_768) >> 16) as i32
                };
                let norm = if sv >= bg {
                    255u8
                } else {
                    let denom = bg.max(64);
                    (255 - ((bg - sv) * 255 + denom / 2) / denom).clamp(0, 255) as u8
                };
                if norm < best {
                    best = norm;
                }
            }
            out[dst_row + x] = best;
        }
    }

    stretch_masked_faint_ink(width, height, &mut out);

    Some(OcrRaster {
        width,
        height,
        pixels: Pixels::Gray(out),
        rendered_width_px: raster.rendered_width_px,
        rendered_height_px: raster.rendered_height_px,
        preprocess_inverse: raster.preprocess_inverse,
        diagnostic: raster.diagnostic.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray_raster(w: usize, h: usize, data: Vec<u8>) -> OcrRaster {
        let mut r = OcrRaster::from_rgb(w, h, Vec::new());
        r.pixels = Pixels::Gray(data);
        r
    }

    #[test]
    fn probe_skips_clean_binary_mild_gradient_and_dark_pages() {
        let (w, h) = (640, 640);
        // Clean black text on white paper
        let mut clean = vec![255u8; w * h];
        for row in (60..580).step_by(32) {
            for dy in 0..10 {
                for x in 40..600 {
                    if (x / 6) % 2 == 0 {
                        clean[(row + dy) * w + x] = 15;
                    }
                }
            }
        }
        assert!(!needs_local_background(&gray_raster(w, h, clean.clone())));

        // Mild illumination gradient (0.84..1.0) over crisp dark text: global
        // Otsu still separates paper (214..255) from ink (0..20) cleanly.
        let mut mild = vec![255u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let mult = 0.84 + 0.16 * (x as f64 / (w - 1) as f64);
                mild[y * w + x] = (f64::from(clean[y * w + x]) * mult).round() as u8;
            }
        }
        assert!(!needs_local_background(&gray_raster(w, h, mild)));

        // Binary 1-bit page
        let binary: Vec<u8> = clean
            .iter()
            .map(|&v| if v < 128 { 0 } else { 255 })
            .collect();
        assert!(!needs_local_background(&gray_raster(w, h, binary)));

        // Dark-background page with white text
        let dark: Vec<u8> = clean.iter().map(|&v| 255 - v).collect();
        assert!(!needs_local_background(&gray_raster(w, h, dark)));

        // Uneven dark-background page with white text must also stay untouched.
        let mut dark_uneven = vec![20u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let bg = 15 + ((50 * x) / (w - 1)) as u8;
                dark_uneven[y * w + x] = if clean[y * w + x] < 128 { 240 } else { bg };
            }
        }
        assert!(!needs_local_background(&gray_raster(w, h, dark_uneven)));
    }

    #[test]
    fn probe_detects_majority_shadow_that_flips_otsu_polarity() {
        let (w, h) = (640, 640);
        let mut data = vec![245u8; w * h];
        // Right 55% of the page sits in shade (173), flipping Otsu `hi_value` to 0.
        for y in 0..h {
            for x in (w * 45 / 100)..w {
                data[y * w + x] = 173;
            }
        }
        for row in (60..580).step_by(32) {
            for dy in 0..4 {
                for x in 40..600 {
                    if (x / 8) % 2 == 0 {
                        data[(row + dy) * w + x] = data[(row + dy) * w + x].saturating_sub(54);
                    }
                }
            }
        }
        assert!(needs_local_background(&gray_raster(w, h, data)));
    }

    #[test]
    fn probe_and_normalizer_flatten_horizontal_shadow() {
        let (w, h) = (640, 640);
        let mut data = vec![245u8; w * h];
        for row in (60..580).step_by(32) {
            for dy in 0..4 {
                for x in 40..600 {
                    if (x / 8) % 2 == 0 {
                        data[(row + dy) * w + x] = 191;
                    }
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let shade = (63.0 * x as f64 / (w - 1) as f64).round() as u8;
                data[y * w + x] = data[y * w + x].saturating_sub(shade);
            }
        }
        let raster = gray_raster(w, h, data);
        assert!(needs_local_background(&raster));

        let norm = normalize_local_background(&raster, 200.0).unwrap();
        let px = norm.pixels.as_slice();
        // Paper on both left and right sides should flatten near white, while
        // ink strokes (`(x / 8) % 2 == 0`) on both sides stay dark below Otsu.
        assert!(px[20 * w + 40] >= 250);
        assert!(px[20 * w + 600] >= 250);
        assert!(px[62 * w + 48] <= 205);
        assert!(px[62 * w + 580] <= 190);
    }

    #[test]
    fn probe_and_normalizer_recover_faint_text_beside_compact_stamp() {
        let (w, h) = (640, 640);
        let mut data = vec![255u8; w * h];
        for row in (60..460).step_by(28) {
            for dy in 0..4 {
                for x in 40..600 {
                    if (x / 6) % 2 == 0 {
                        data[(row + dy) * w + x] = 229;
                    }
                }
            }
        }
        // Small solid dark stamp (48x48) that dominates global Otsu.
        for y in 540..588 {
            for x in 500..548 {
                data[y * w + x] = 20;
            }
        }
        let raster = gray_raster(w, h, data);
        assert!(needs_local_background(&raster));

        let norm = normalize_local_background(&raster, 200.0).unwrap();
        let px = norm.pixels.as_slice();
        let mut hist = [0i32; 256];
        for &v in px {
            hist[usize::from(v)] += 1;
        }
        let (t, hi) = otsu_threshold_hist(&[hist])[0];
        assert_eq!(hi, 1);
        let faint_ink_value = px[62 * w + 48];
        let paper_value = px[20 * w + 40];
        assert!(
            i32::from(faint_ink_value) <= t && i32::from(paper_value) > t,
            "normalized Otsu t={t} must separate faint ink ({faint_ink_value}) from paper ({paper_value})"
        );
    }

    #[test]
    fn probe_and_normalizer_remove_translucent_colour_stamp_over_text() {
        let (w, h) = (640, 640);
        let mut rgb = vec![255u8; w * h * 3];
        for row in (80..540).step_by(36) {
            for dy in 0..4 {
                for x in 40..600 {
                    if (x / 8) % 2 == 0 {
                        let i = ((row + dy) * w + x) * 3;
                        rgb[i..i + 3].copy_from_slice(&[20, 20, 20]);
                    }
                }
            }
        }
        // Translucent red stamp over ~16% of the page (so global per-channel
        // Otsu marks G/B informative with hi_value=1 and turns the stamp black).
        for y in 200..340 {
            for x in 80..560 {
                let i = (y * w + x) * 3;
                rgb[i] = (f64::from(rgb[i]) * 0.82).round() as u8;
                rgb[i + 1] = (f64::from(rgb[i + 1]) * 0.16).round() as u8;
                rgb[i + 2] = (f64::from(rgb[i + 2]) * 0.16).round() as u8;
            }
        }
        let raster = OcrRaster::from_rgb(w, h, rgb);
        assert!(needs_local_background(&raster));

        let norm = normalize_local_background(&raster, 200.0).unwrap();
        let px = norm.pixels.as_slice();
        // Stamp background becomes near white (including right on the sharp
        // top edge `y = 200` with no border strike-through) while text stays dark.
        assert!(px[200 * w + 200] >= 250);
        assert!(px[201 * w + 200] >= 250);
        assert!(px[210 * w + 200] >= 250);
        assert!(px[226 * w + 96] <= 40);
    }

    #[test]
    fn rejects_oversized_dimensions_without_allocating() {
        let raster = OcrRaster {
            width: 10_000,
            height: 7_000,
            pixels: Pixels::Gray(Vec::new()),
            rendered_width_px: None,
            rendered_height_px: None,
            preprocess_inverse: None,
            diagnostic: None,
        };
        assert!(!needs_local_background(&raster));
        assert!(normalize_local_background(&raster, 300.0).is_none());
    }
}
