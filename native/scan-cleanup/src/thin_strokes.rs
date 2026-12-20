//! Thin-stroke completion for thresholded text.
//!
//! A threshold keeps a stroke only where its gray core is darker than the cut.
//! A hairline narrower than the scanner's blur never reaches that depth, so the
//! cut drops exactly the joins of high-contrast faces: the bowl of `a`, the
//! shoulders of `m` and `n`, the tails of `q` and `r`. The glyph falls apart
//! even though the scan shows the stroke clearly.
//!
//! The scan still records such a stroke as a gray valley: a line of pixels
//! darker than the paper beside them on both sides. This pass restores that
//! valley line, one or two pixels wide, so stems keep the threshold's edge and
//! only the missing hairline comes back. It adds a valley only where it bridges
//! kept ink or runs on as a real tail, because the soft rim around a round dot
//! or a stem end is also darker than paper along its arc and must stay paper.
//!
//! A valley's depth is the pixel's depth below paper plus that of its darker
//! neighbour across the line. A hairline that straddles two pixel rows splits
//! its darkness between them; the sum measures it the same either way.

use crate::{bw::paper_reference, calibration::PageCalibration};
use scan_primitives::parallel::{self, prelude::*};
use scan_primitives::{
    morphology::{rectangular_gray_band_into, BandedGrayScratch},
    BinaryImage, ComponentMap, GrayImage,
};

/// Paper minus ink core below which a page has no print to complete.
const MIN_PAGE_DEPTH: u8 = 48;
/// Shallowest valley depth that can be a printed stroke. Paper grain and
/// show-through on ordinary scans stay below it.
const MIN_VALLEY_DEPTH: i16 = 40;
/// A stroke's valley depth must reach this fraction of the page's ink depth.
const VALLEY_DEPTH_FRACTION: f64 = 0.375;
/// Both sides of a valley must rise by this fraction of the page's ink depth.
/// A weakly printed stem beside a glyph's own interior rises little on that
/// side, yet it is a line; the depth above still keeps show-through out.
const VALLEY_RISE_FRACTION: f64 = 0.08;
/// Each profile direction with the direction along the stroke it would cross.
const DIRECTIONS: [((isize, isize), (isize, isize)); 4] = [
    ((1, 0), (0, 1)),
    ((0, 1), (1, 0)),
    ((1, 1), (1, -1)),
    ((1, -1), (1, 1)),
];

#[derive(Clone, Copy)]
struct ValleyContrast {
    depth: i16,
    rise: i16,
}

struct ValleyScale {
    /// Half-width, in pixels, of the profile a valley must be the minimum of.
    radius: usize,
    /// Radius of the local paper estimate; it must see past a glyph interior.
    paper_radius: usize,
    /// A valley touching kept ink at one place survives only this long.
    tail_length: usize,
}

impl ValleyScale {
    // The page's measured strokes set the scale. The declared DPI cannot: a
    // PDF that places a 300 DPI scan at 72 DPI would shrink every window.
    // An enlarged leaf's lattice spans several output pixels per pixel of its
    // own grid, and every window, floors included, spans them with it.
    fn from_calibration(calibration: PageCalibration) -> Self {
        let own_grid = if !calibration.valid {
            Self {
                radius: 2,
                paper_radius: 8,
                tail_length: 12,
            }
        } else {
            Self {
                radius: (calibration.stroke_width_px / 3.0).round().clamp(2.0, 4.0) as usize,
                paper_radius: (calibration.x_height_px / 2.0).round().clamp(4.0, 24.0) as usize,
                tail_length: (calibration.x_height_px * 0.4).round().max(8.0) as usize,
            }
        };
        let scale = calibration.config.lattice_scale.0;
        if scale == 1.0 {
            return own_grid;
        }
        let on_lattice = |pixels: usize| (pixels as f64 * scale).round() as usize;
        Self {
            radius: on_lattice(own_grid.radius),
            paper_radius: on_lattice(own_grid.paper_radius),
            tail_length: on_lattice(own_grid.tail_length),
        }
    }
}

/// The valley lines of the thin strokes that `binary` dropped.
#[cfg(test)]
fn restored_thin_strokes(
    binary: &BinaryImage,
    raw: &GrayImage,
    calibration: PageCalibration,
) -> BinaryImage {
    restored_thin_strokes_with_capture_contrast(binary, raw, calibration, false)
}

#[cfg(test)]
pub(crate) fn restored_thin_strokes_with_capture_contrast(
    binary: &BinaryImage,
    raw: &GrayImage,
    calibration: PageCalibration,
    capture_detail: bool,
) -> BinaryImage {
    restored_thin_strokes_with_paper(binary, raw, calibration, capture_detail, None)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `base + 32 <= lp_row.len().min(raw_row.len())`.
unsafe fn thin_stroke_candidates_word_avx2(
    lp_row: &[u8],
    raw_row: &[u8],
    base: usize,
    min_delta: u8,
) -> u32 {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_movemask_epi8,
        _mm256_set1_epi8, _mm256_subs_epu8,
    };
    let p = _mm256_loadu_si256(lp_row.as_ptr().add(base).cast());
    let r = _mm256_loadu_si256(raw_row.as_ptr().add(base).cast());
    let v_min = _mm256_set1_epi8(min_delta as i8);
    let diff = _mm256_subs_epu8(p, r);
    let hit = _mm256_cmpeq_epi8(_mm256_max_epu8(diff, v_min), diff);
    (_mm256_movemask_epi8(hit) as u32).reverse_bits()
}

pub(crate) fn restored_thin_strokes_with_paper(
    binary: &BinaryImage,
    raw: &GrayImage,
    calibration: PageCalibration,
    capture_detail: bool,
    raw_paper_reference: Option<&mut Option<u8>>,
) -> BinaryImage {
    let none = || BinaryImage::new(binary.width(), binary.height());
    let width = raw.width();
    let height = raw.height();
    if (binary.width(), binary.height()) != (width, height) || binary.count_black() == 0 {
        return none();
    }
    let page_paper = match raw_paper_reference {
        Some(slot) => *slot.get_or_insert_with(|| paper_reference(raw)),
        None => paper_reference(raw),
    };
    let Some(contrast) = valley_contrast(binary, raw, page_paper, capture_detail) else {
        return none();
    };
    let scale = ValleyScale::from_calibration(calibration);
    // `2 * (paper - raw) >= contrast.depth` <=> `paper - raw >= ceil(contrast.depth / 2)`
    // (when `contrast.depth > 0`, which is guaranteed since `MIN_VALLEY_DEPTH == 40`).
    let min_delta = ((contrast.depth.max(0) + 1) / 2).min(255) as u8;
    // Stream `local_paper` per horizontal band in L2-resident scratch instead of
    // allocating a full-resolution `erode_gray` image (~35 MiB at 600 DPI).
    let mut valleys = BinaryImage::new(width, height);
    let wpl = valleys.words_per_line();
    let clamped_pr = scale.paper_radius.min(height.saturating_sub(1));
    let block_len = clamped_pr * 2 + 1;
    let parallel_run = width.saturating_mul(height) >= 65_536;
    let band_rows = if parallel_run {
        height
            .div_ceil(parallel::current_num_threads().saturating_mul(2).max(1))
            .max(block_len.saturating_mul(2))
            .max(64)
            .min(height)
    } else {
        height
    };
    #[derive(Default)]
    struct ThinBandScratch {
        morph: BandedGrayScratch,
        local_paper: Vec<u8>,
    }
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    let process_band = |scratch: &mut ThinBandScratch, (band, out_words): (usize, &mut [u32])| {
        let first_y = band * band_rows;
        let count = out_words.len() / wpl;
        let end_y = first_y + count;
        scratch.local_paper.resize(count * width, 0);
        rectangular_gray_band_into(
            raw,
            first_y,
            end_y,
            scale.paper_radius,
            scale.paper_radius,
            true,
            &mut scratch.local_paper,
            &mut scratch.morph,
        );
        let full_words = width / 32;
        let rem_base = full_words * 32;
        for local_y in 0..count {
            let y = first_y + local_y;
            let raw_row = raw.row(y);
            let lp_row = &scratch.local_paper[local_y * width..(local_y + 1) * width];
            let bin_words = binary.row_words(y);
            let out_row = &mut out_words[local_y * wpl..(local_y + 1) * wpl];
            for wi in 0..full_words {
                let bw = bin_words[wi];
                if bw == u32::MAX {
                    continue;
                }
                let base = wi * 32;
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                let mut candidates = {
                    use core::arch::wasm32::{
                        i8x16_bitmask, u8x16_ge, u8x16_splat, u8x16_sub_sat, v128, v128_load,
                    };
                    let v_min = u8x16_splat(min_delta);
                    let rp = raw_row.as_ptr();
                    let lp = lp_row.as_ptr();
                    let (m0, m1) = unsafe {
                        let r0 = v128_load(rp.add(base).cast::<v128>());
                        let r1 = v128_load(rp.add(base + 16).cast::<v128>());
                        let p0 = v128_load(lp.add(base).cast::<v128>());
                        let p1 = v128_load(lp.add(base + 16).cast::<v128>());
                        (
                            i8x16_bitmask(u8x16_ge(u8x16_sub_sat(p0, r0), v_min)),
                            i8x16_bitmask(u8x16_ge(u8x16_sub_sat(p1, r1), v_min)),
                        )
                    };
                    let mask = (u32::from(m0.reverse_bits()) << 16) | u32::from(m1.reverse_bits());
                    mask & !bw
                };
                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                let mut candidates = {
                    use core::arch::aarch64::{
                        vandq_u8, vcgeq_u8, vdupq_n_u8, vgetq_lane_u32, vld1q_u8, vpaddq_u8,
                        vqsubq_u8, vreinterpretq_u32_u8,
                    };
                    const BIT_WEIGHTS: [u8; 16] =
                        [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
                    let rp = raw_row.as_ptr();
                    let lp = lp_row.as_ptr();
                    // SAFETY: `base + 32 <= full_words * 32 <= width`.
                    let mask = unsafe {
                        let v_min = vdupq_n_u8(min_delta);
                        let weights = vld1q_u8(BIT_WEIGHTS.as_ptr());
                        let r0 = vld1q_u8(rp.add(base));
                        let r1 = vld1q_u8(rp.add(base + 16));
                        let p0 = vld1q_u8(lp.add(base));
                        let p1 = vld1q_u8(lp.add(base + 16));
                        let m0 = vcgeq_u8(vqsubq_u8(p0, r0), v_min);
                        let m1 = vcgeq_u8(vqsubq_u8(p1, r1), v_min);
                        let q1 = vpaddq_u8(vandq_u8(m0, weights), vandq_u8(m1, weights));
                        let q2 = vpaddq_u8(q1, q1);
                        let q3 = vpaddq_u8(q2, q2);
                        u32::from_be(vgetq_lane_u32::<0>(vreinterpretq_u32_u8(q3)))
                    };
                    mask & !bw
                };
                #[cfg(not(any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    all(target_arch = "aarch64", target_feature = "neon")
                )))]
                let mut candidates = {
                    let scalar_word = || {
                        let lp_chunk = &lp_row[base..base + 32];
                        let raw_chunk = &raw_row[base..base + 32];
                        let mut mask = 0u32;
                        for bit in 0..32 {
                            mask |= u32::from(
                                lp_chunk[bit].saturating_sub(raw_chunk[bit]) >= min_delta,
                            ) << (31 - bit);
                        }
                        mask
                    };
                    #[cfg(target_arch = "x86_64")]
                    let mask = if has_avx2 {
                        // SAFETY: `has_avx2` verified AVX2 support and `base + 32 <= width`.
                        unsafe {
                            thin_stroke_candidates_word_avx2(lp_row, raw_row, base, min_delta)
                        }
                    } else {
                        scalar_word()
                    };
                    #[cfg(not(target_arch = "x86_64"))]
                    let mask = scalar_word();
                    mask & !bw
                };
                if candidates == 0 {
                    continue;
                }
                let mut word = 0u32;
                while candidates != 0 {
                    let bit = candidates.leading_zeros() as usize;
                    let bm = 1u32 << (31 - bit);
                    candidates &= !bm;
                    let x = base + bit;
                    if is_valley(raw, i16::from(lp_row[x]), x, y, scale.radius, contrast) {
                        word |= bm;
                    }
                }
                out_row[wi] = word;
            }
            if rem_base < width {
                let bw = bin_words[full_words];
                let mut word = 0u32;
                for bit in 0..(width - rem_base) {
                    let bm = 1u32 << (31 - bit);
                    if bw & bm != 0 {
                        continue;
                    }
                    let x = rem_base + bit;
                    let paper = i16::from(lp_row[x]);
                    if 2 * (paper - i16::from(raw_row[x])) >= contrast.depth
                        && is_valley(raw, paper, x, y, scale.radius, contrast)
                    {
                        word |= bm;
                    }
                }
                out_row[full_words] = word;
            }
        }
    };
    if parallel_run {
        valleys
            .words_mut()
            .par_chunks_mut(wpl * band_rows)
            .enumerate()
            .for_each_init(ThinBandScratch::default, process_band);
    } else {
        let mut scratch = ThinBandScratch::default();
        valleys
            .words_mut()
            .chunks_mut(wpl * band_rows)
            .enumerate()
            .for_each(|item| process_band(&mut scratch, item));
    }
    if valleys.count_black() == 0 {
        return none();
    }
    bridging_valleys(binary, &valleys, &scale)
}

/// The valley contrast for this page, measured from `page_paper` down to the
/// core of its kept ink, or `None` when the page has no print.
fn valley_contrast(
    binary: &BinaryImage,
    raw: &GrayImage,
    page_paper: u8,
    capture_detail: bool,
) -> Option<ValleyContrast> {
    let width = raw.width();
    let height = raw.height();
    let accum_row = |ink: &mut [usize; 256], y: usize| {
        let row = raw.row(y);
        for (wi, &word) in binary.row_words(y).iter().enumerate() {
            let mut bits = word;
            if bits == 0 {
                continue;
            }
            let base = wi * 32;
            while bits != 0 {
                let bit = bits.leading_zeros() as usize;
                bits &= !(1u32 << (31 - bit));
                let x = base + bit;
                if x < width {
                    ink[usize::from(row[x])] += 1;
                }
            }
        }
    };
    let ink = if width.saturating_mul(height) >= 262_144 {
        const STRIP: usize = 64;
        (0..height.div_ceil(STRIP))
            .into_par_iter()
            .map(|strip| {
                let mut local = [0usize; 256];
                let y0 = strip * STRIP;
                let y1 = (y0 + STRIP).min(height);
                for y in y0..y1 {
                    accum_row(&mut local, y);
                }
                local
            })
            .reduce(
                || [0usize; 256],
                |mut a, b| {
                    for i in 0..256 {
                        a[i] += b[i];
                    }
                    a
                },
            )
    } else {
        let mut local = [0usize; 256];
        for y in 0..height {
            accum_row(&mut local, y);
        }
        local
    };
    let ink_core = histogram_quantile(&ink, 0.1)?;
    let page_depth = page_paper.checked_sub(ink_core)?;
    let fraction = |value: f64| (f64::from(page_depth) * value).round() as i16;
    (page_depth >= MIN_PAGE_DEPTH).then(|| ValleyContrast {
        // Low-contrast marks on camera-captured paper are clipped by the
        // page's strongest dark print more often than scanner text. Keep the
        // same two-sided native-scale valley and connection checks; use the
        // original source, not the sharpened tonal estimates, as evidence.
        depth: if capture_detail {
            fraction(0.24).max(36)
        } else {
            fraction(VALLEY_DEPTH_FRACTION).max(MIN_VALLEY_DEPTH)
        },
        rise: fraction(if capture_detail {
            0.06
        } else {
            VALLEY_RISE_FRACTION
        }),
    })
}

fn histogram_quantile(histogram: &[usize; 256], fraction: f64) -> Option<u8> {
    let total = histogram.iter().sum::<usize>();
    if total == 0 {
        return None;
    }
    let rank = ((total - 1) as f64 * fraction).floor() as usize;
    let mut cumulative = 0usize;
    histogram
        .iter()
        .position(|&count| {
            cumulative += count;
            cumulative > rank
        })
        .map(|level| level as u8)
}

/// Whether `(x, y)` lies on a line: the darkest point of a profile through it
/// that is deep enough below `paper` and rises on both sides within `radius`
/// pixels. A point that is also darker-flanked along that line is a narrow gap
/// between two inks.
fn is_valley(
    raw: &GrayImage,
    paper: i16,
    x: usize,
    y: usize,
    radius: usize,
    contrast: ValleyContrast,
) -> bool {
    let width = raw.width();
    let height = raw.height();
    if radius > 0 && x >= radius && x + radius < width && y >= radius && y + radius < height {
        let stride = raw.stride();
        let data = raw.data();
        let center_idx = y.wrapping_mul(stride).wrapping_add(x);
        debug_assert!(center_idx < data.len());
        let center_u8 = data[center_idx];
        let center = i16::from(center_u8);
        let base_depth = paper - center;
        let along_threshold = center - contrast.rise;
        let s = stride as isize;
        let radius_i = radius as isize;
        // (across_stride, along_stride) matching `DIRECTIONS`.
        let dir_strides = [(1isize, s), (s, 1isize), (s + 1, 1 - s), (1 - s, s + 1)];
        // SAFETY: `radius > 0`, `x >= radius`, `x + radius < width`, `y >= radius`,
        // `y + radius < height`, and `data.len() >= (height - 1) * stride + width`,
        // so `center_ptr.offset((dy * s + dx) * step)` is in-bounds for all
        // `|dx| <= 1, |dy| <= 1, |step| <= radius`.
        let center_ptr = unsafe { data.as_ptr().add(center_idx) };
        for (da, dl) in dir_strides {
            let p1 = unsafe { *center_ptr.offset(da) };
            if p1 < center_u8 {
                continue;
            }
            let m1 = unsafe { *center_ptr.offset(-da) };
            if m1 < center_u8 {
                continue;
            }
            let darker_neighbour = i16::from(p1.min(m1));
            let depth = base_depth + (paper - darker_neighbour).max(0);
            if depth < contrast.depth {
                continue;
            }
            let (rim0, rim1) = if radius == 1 {
                (p1, m1)
            } else {
                let da_r = da.wrapping_mul(radius_i);
                let pr = unsafe { *center_ptr.offset(da_r) };
                if pr < center_u8 {
                    continue;
                }
                let mr = unsafe { *center_ptr.offset(-da_r) };
                if mr < center_u8 {
                    continue;
                }
                (pr, mr)
            };
            if i16::from(rim0.min(rim1)) - center < contrast.rise {
                continue;
            }
            if radius > 2 {
                let mut ok = true;
                let mut step = 2isize;
                while step < radius_i {
                    let off = da.wrapping_mul(step);
                    let pv = unsafe { *center_ptr.offset(off) };
                    let mv = unsafe { *center_ptr.offset(-off) };
                    if pv < center_u8 || mv < center_u8 {
                        ok = false;
                        break;
                    }
                    step += 1;
                }
                if !ok {
                    continue;
                }
            }
            if along_threshold >= 0 {
                let mut dark_pos = false;
                let mut step = 1isize;
                while step <= radius_i {
                    if i16::from(unsafe { *center_ptr.offset(dl.wrapping_mul(step)) })
                        <= along_threshold
                    {
                        dark_pos = true;
                        break;
                    }
                    step += 1;
                }
                if dark_pos {
                    let mut dark_neg = false;
                    let mut step = 1isize;
                    while step <= radius_i {
                        if i16::from(unsafe { *center_ptr.offset(-dl.wrapping_mul(step)) })
                            <= along_threshold
                        {
                            dark_neg = true;
                            break;
                        }
                        step += 1;
                    }
                    if dark_neg {
                        continue;
                    }
                }
            }
            return true;
        }
        return false;
    }

    is_valley_border(raw, paper, x, y, radius, contrast)
}

fn is_valley_border(
    raw: &GrayImage,
    paper: i16,
    x: usize,
    y: usize,
    radius: usize,
    contrast: ValleyContrast,
) -> bool {
    let center = i16::from(raw.get(x, y));
    let sample = |(dx, dy): (isize, isize), step: isize| {
        let sx = x.checked_add_signed(dx * step)?;
        let sy = y.checked_add_signed(dy * step)?;
        (sx < raw.width() && sy < raw.height()).then(|| i16::from(raw.get(sx, sy)))
    };
    let steps = 1..=radius as isize;
    DIRECTIONS.iter().any(|&(across, along)| {
        let mut darker_neighbour = i16::MAX;
        let mut rim = [i16::MAX; 2];
        for step in steps.clone() {
            for (side, sign) in [1isize, -1].into_iter().enumerate() {
                match sample(across, sign * step) {
                    Some(value) if value >= center => rim[side] = value,
                    _ => return false,
                }
                if step == 1 {
                    darker_neighbour = darker_neighbour.min(rim[side]);
                }
            }
        }
        let depth = (paper - center) + (paper - darker_neighbour).max(0);
        let darker_along = |sign: isize| {
            steps.clone().any(|step| {
                sample(along, sign * step).is_some_and(|value| center - value >= contrast.rise)
            })
        };
        depth >= contrast.depth
            && rim[0].min(rim[1]) - center >= contrast.rise
            && !(darker_along(1) && darker_along(-1))
    })
}

/// Keeps the valley components that bridge two kept glyph parts, touch one
/// part at two separate places, or run on as a tail. A short valley touching
/// ink at a single place is the rim of a dot or stem end.
fn bridging_valleys(
    binary: &BinaryImage,
    valleys: &BinaryImage,
    scale: &ValleyScale,
) -> BinaryImage {
    #[derive(Clone, Copy)]
    struct Contact {
        ink_label: u32,
        bridges: bool,
        left: usize,
        top: usize,
        right: usize,
        bottom: usize,
    }
    let (ink, valley_map) = parallel::join(
        || ComponentMap::from_binary(binary),
        || ComponentMap::from_binary(valleys),
    );
    let mut contacts: Vec<Option<Contact>> = vec![None; valley_map.components().len() + 1];
    let max_x = binary.width().saturating_sub(1);
    let max_y = binary.height().saturating_sub(1);
    valley_map.for_each_run(|y, x0, x1, label| {
        let ny_lo = y.saturating_sub(1);
        let ny_hi = (y + 1).min(max_y);
        let entry = &mut contacts[label as usize];
        for x in x0..x1 {
            let nx_lo = x.saturating_sub(1);
            let nx_hi = (x + 1).min(max_x);
            for ny in ny_lo..=ny_hi {
                for nx in nx_lo..=nx_hi {
                    if !binary.get(nx, ny) {
                        continue;
                    }
                    let ink_label = ink.label_at(nx, ny);
                    match entry {
                        None => {
                            *entry = Some(Contact {
                                ink_label,
                                bridges: false,
                                left: nx,
                                top: ny,
                                right: nx,
                                bottom: ny,
                            });
                        }
                        Some(contact) => {
                            contact.bridges |= contact.ink_label != ink_label;
                            contact.left = contact.left.min(nx);
                            contact.top = contact.top.min(ny);
                            contact.right = contact.right.max(nx);
                            contact.bottom = contact.bottom.max(ny);
                        }
                    }
                }
            }
        }
    });
    let separate_contacts = 2 * scale.radius + 2;
    valley_map.retain(|component| {
        contacts[component.label as usize].is_some_and(|contact| {
            contact.bridges
                || (contact.right - contact.left).max(contact.bottom - contact.top)
                    >= separate_contacts
                || component.area >= scale.tail_length
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::CalibrationConfig;

    const PAPER: f64 = 225.0;
    const INK: f64 = 60.0;
    const MIDPOINT: u8 = 142;
    /// The narrow blur of a sharp scan.
    const SHARP: [f64; 3] = [1.0, 6.0, 1.0];
    /// The wide blur of ink seen through the paper.
    const SOFT: [f64; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    /// A blur between the two, crisp enough for a dot's rim to be a valley.
    const MEDIUM: [f64; 3] = [1.0, 2.0, 1.0];

    fn calibration() -> PageCalibration {
        PageCalibration {
            effective_dpi: 300.0,
            stroke_width_px: 6.0,
            x_height_px: 30.0,
            valid: true,
            config: CalibrationConfig::default(),
        }
    }

    /// Sharp ink coverage, painted in before the scanner blur.
    struct Sheet {
        width: usize,
        height: usize,
        coverage: Vec<f64>,
    }

    impl Sheet {
        fn new(width: usize, height: usize) -> Self {
            Self {
                width,
                height,
                coverage: vec![0.0; width * height],
            }
        }

        fn fill_disk(&mut self, center_x: f64, center_y: f64, radius: f64) {
            for y in 0..self.height {
                for x in 0..self.width {
                    if (x as f64 - center_x).hypot(y as f64 - center_y) <= radius {
                        self.coverage[y * self.width + x] = 1.0;
                    }
                }
            }
        }

        fn fill(&mut self, left: usize, top: usize, right: usize, bottom: usize, coverage: f64) {
            for y in top..=bottom {
                for x in left..=right {
                    let cell = &mut self.coverage[y * self.width + x];
                    *cell = cell.max(coverage);
                }
            }
        }

        /// Scans the sheet through a separable, symmetric blur `kernel`.
        fn scan(&self, kernel: &[f64]) -> GrayImage {
            let reach = (kernel.len() / 2) as isize;
            let total = kernel.iter().sum::<f64>();
            let blur = |source: &[f64], horizontal: bool| {
                let mut output = vec![0.0; source.len()];
                for y in 0..self.height {
                    for x in 0..self.width {
                        let mut sum = 0.0;
                        for (tap, weight) in kernel.iter().enumerate() {
                            let offset = tap as isize - reach;
                            let (sx, sy) = if horizontal {
                                (x as isize + offset, y as isize)
                            } else {
                                (x as isize, y as isize + offset)
                            };
                            if (0..self.width as isize).contains(&sx)
                                && (0..self.height as isize).contains(&sy)
                            {
                                sum += weight * source[sy as usize * self.width + sx as usize];
                            }
                        }
                        output[y * self.width + x] = sum / total;
                    }
                }
                output
            };
            let blurred = blur(&blur(&self.coverage, true), false);
            let mut image = GrayImage::new(self.width, self.height, 0);
            for y in 0..self.height {
                for x in 0..self.width {
                    let value = PAPER - blurred[y * self.width + x] * (PAPER - INK);
                    image.set(x, y, value.round() as u8);
                }
            }
            image
        }
    }

    fn threshold(image: &GrayImage) -> BinaryImage {
        BinaryImage::from_fn_parallel(image.width(), image.height(), |x, y| {
            image.get(x, y) <= MIDPOINT
        })
    }

    fn complete(cut: &BinaryImage, image: &GrayImage) -> BinaryImage {
        cut.or(&restored_thin_strokes(cut, image, calibration()))
    }

    fn component_count(binary: &BinaryImage) -> usize {
        ComponentMap::from_binary(binary).components().len()
    }

    /// Two stems joined near their tops by a one-row hairline, as in `n`.
    fn joined_stems(hairline_coverage: f64, kernel: &[f64]) -> GrayImage {
        let mut sheet = Sheet::new(80, 60);
        sheet.fill(10, 10, 15, 50, 1.0);
        sheet.fill(50, 10, 55, 50, 1.0);
        sheet.fill(16, 14, 49, 14, hairline_coverage);
        sheet.scan(kernel)
    }

    #[test]
    fn restores_a_hairline_that_joins_two_stems() {
        // A sub-pixel hairline: its core stays lighter than the midpoint.
        let image = joined_stems(0.525, &SHARP);
        let cut = threshold(&image);
        assert!(
            component_count(&cut) > 1,
            "the midpoint must drop the hairline"
        );

        let completed = complete(&cut, &image);

        assert_eq!(component_count(&completed), 1);
        // Only the hairline row comes back; the stems keep the threshold's edge.
        for y in 0..60 {
            for x in 0..80 {
                if completed.get(x, y) && !cut.get(x, y) {
                    assert_eq!(y, 14, "added ink at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn restores_a_hairline_that_straddles_two_pixel_rows() {
        // A sharp scan splits a sub-pixel hairline between two rows, so
        // neither row alone is as dark as the line.
        let mut sheet = Sheet::new(80, 60);
        sheet.fill(10, 10, 15, 50, 1.0);
        sheet.fill(50, 10, 55, 50, 1.0);
        sheet.fill(16, 14, 49, 15, 0.2625);
        let image = sheet.scan(&SHARP);
        let cut = threshold(&image);
        assert!(
            component_count(&cut) > 1,
            "the midpoint must drop the hairline"
        );

        let completed = complete(&cut, &image);

        assert_eq!(component_count(&completed), 1);
        for y in 0..60 {
            for x in 0..80 {
                if completed.get(x, y) && !cut.get(x, y) {
                    assert!((14..=15).contains(&y), "added ink at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn leaves_the_rim_of_a_dot_as_paper() {
        let mut sheet = Sheet::new(40, 40);
        sheet.fill_disk(19.5, 19.5, 5.0);
        let image = sheet.scan(&MEDIUM);
        let cut = threshold(&image);

        assert_eq!(complete(&cut, &image), cut);
    }

    #[test]
    fn leaves_the_gap_between_touching_serifs_open() {
        let mut sheet = Sheet::new(60, 40);
        sheet.fill(10, 20, 25, 21, 1.0);
        sheet.fill(27, 20, 42, 21, 1.0);
        let image = sheet.scan(&SOFT);
        let cut = threshold(&image);
        assert_eq!(
            component_count(&cut),
            2,
            "the midpoint must keep the gap open"
        );

        assert_eq!(complete(&cut, &image), cut);
    }

    #[test]
    fn restores_a_hairline_from_a_blurred_scan() {
        // A softer scan spreads the hairline over more rows; only its valley
        // row comes back.
        let image = joined_stems(1.0, &SOFT);
        let cut = threshold(&image);
        assert!(
            component_count(&cut) > 1,
            "the midpoint must drop the hairline"
        );

        let completed = complete(&cut, &image);

        assert_eq!(component_count(&completed), 1);
        for y in 0..60 {
            for x in 0..80 {
                if completed.get(x, y) && !cut.get(x, y) {
                    assert_eq!(y, 14, "added ink at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn restores_a_hairline_that_runs_beside_a_gray_shoulder() {
        // A weakly printed stem rises only a little on the side where the
        // glyph's own blur lies; it is still a line.
        let mut sheet = Sheet::new(80, 60);
        sheet.fill(10, 10, 15, 50, 1.0);
        sheet.fill(50, 10, 55, 50, 1.0);
        sheet.fill(16, 11, 49, 13, 0.33);
        sheet.fill(16, 14, 49, 14, 0.525);
        let image = sheet.scan(&SHARP);
        let cut = threshold(&image);
        assert!(
            component_count(&cut) > 1,
            "the midpoint must drop the hairline"
        );
        let completed = complete(&cut, &image);
        assert_eq!(component_count(&completed), 1);
        for y in 0..60 {
            for x in 0..80 {
                if completed.get(x, y) && !cut.get(x, y) {
                    assert_eq!(y, 14, "added ink at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn leaves_shallow_show_through_between_stems_as_paper() {
        let image = joined_stems(0.3, &SHARP);
        let cut = threshold(&image);

        assert_eq!(complete(&cut, &image), cut);
    }

    #[test]
    fn is_valley_interior_fast_path_matches_reference_exactly() {
        let (w, h) = (37usize, 31usize);
        let mut raw = GrayImage::new(w, h, 225);
        for y in 0..h {
            for x in 0..w {
                let mut v = ((x * 53 + y * 97 + (x ^ y) * 29) % 210 + 30) as u8;
                if y == 15 || x == 18 || x == y {
                    v = v.min(110);
                }
                raw.set(x, y, v);
            }
        }
        let contrasts = [
            ValleyContrast {
                depth: 40,
                rise: 10,
            },
            ValleyContrast {
                depth: 85,
                rise: 18,
            },
            ValleyContrast { depth: 36, rise: 0 },
        ];
        for radius in 0..=4 {
            for contrast in contrasts {
                for paper in [210i16, 235] {
                    for y in 0..h {
                        for x in 0..w {
                            assert_eq!(
                                is_valley(&raw, paper, x, y, radius, contrast),
                                is_valley_border(&raw, paper, x, y, radius, contrast),
                                "mismatch at ({x},{y}) r={radius} depth={} rise={}",
                                contrast.depth,
                                contrast.rise
                            );
                        }
                    }
                }
            }
        }
    }
}
