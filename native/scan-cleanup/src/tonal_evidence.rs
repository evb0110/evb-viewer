use scan_primitives::{
    morphology::{dilate, erode, erode_gray},
    threshold::otsu_from_histogram,
    BinaryImage, ComponentMap, GrayImage,
};

/// Inset excluded on each side when measuring interior tonal mass so dark
/// scanner rails and outer leaf edges do not masquerade as image tone.
const INTERIOR_INSET_FRACTION: f64 = 0.04;
/// Maximum 1-pixel gradient for a midtone pixel to count as smooth interior
/// tone rather than a crisp antialiased glyph edge.
const LOW_GRADIENT_MIDTONE_MAX_DIFF: u8 = 12;
/// Minimum depth below the page's upper paper reference (p92) for a pixel to
/// count as non-paper midtone.
const LOW_GRADIENT_MIDTONE_PAPER_MARGIN: u8 = 12;
/// Minimum elevation above the darkest ink tail (p02) for a pixel to count as
/// midtone rather than solid black ink.
const LOW_GRADIENT_MIDTONE_INK_MARGIN: u8 = 25;
/// Minimum absolute smoothed interior residual (gray levels) after 2-level Otsu
/// reconstruction outside the 2-pixel binary transition halo.
const COHERENT_RESIDUAL_MIN_DELTA: f64 = 12.0;
/// Minimum coarse-tile p80 deficit below the fitted paper plane (gray levels)
/// to mark a tile as part of a bounded non-paper plate.
const SUB_PAPER_PLATE_MIN_DEFICIT: f64 = 8.0;
/// Minimum connected area fraction of a bounded sub-paper plate component.
const SUB_PAPER_PLATE_MIN_AREA_FRACTION: f64 = 0.08;
/// Minimum width fraction of a bounded sub-paper plate component.
const SUB_PAPER_PLATE_MIN_WIDTH_FRACTION: f64 = 0.20;
/// Minimum height fraction of a bounded sub-paper plate component.
const SUB_PAPER_PLATE_MIN_HEIGHT_FRACTION: f64 = 0.12;
/// Minimum fraction of low-gradient interior midtone pixels inside a candidate
/// bounded plate component to accept it as tonal content rather than a shadow.
pub(crate) const COMPONENT_MIN_LOW_GRADIENT_MIDTONE_FRACTION: f64 = 0.10;

/// Classifier-independent tonal preservation thresholds.
///
/// Measured across 53 real leaves (14 manuscript plates + 1 book plate vs. 38
/// clean, dictionary, aged, and soft-gutter text leaves):
/// - Text leaves: `rawLGM <= 0.032`, `cohRes <= 0.012`, `pltT8 <= 0.055`
/// - Tonal plates: `rawLGM >= 0.149`, and either `cohRes >= 0.028` or
///   bounded `pltT8 >= 0.330` (full-bleed plates clear `cohRes`).
pub const TONAL_PRESERVATION_MIN_LOW_GRADIENT_MIDTONE: f64 = 0.08;
pub const TONAL_PRESERVATION_MIN_COHERENT_RESIDUAL: f64 = 0.025;
pub const TONAL_PRESERVATION_MIN_SUB_PAPER_PLATE: f64 = 0.15;

/// Classifier-independent measurements of whether binarizing a grayscale leaf
/// destroys spatially coherent continuous-tone structure.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BilevelTonalEvidence {
    /// Fraction of inset interior pixels that lie strictly between ink and
    /// paper with low local gradient (not on a crisp glyph transition edge).
    pub low_gradient_midtone_fraction: f64,
    /// Fraction of pixels outside the 2-pixel binary edge halo whose 5x5
    /// smoothed residual against a 2-level Otsu reconstruction exceeds noise.
    pub coherent_binarization_residual_fraction: f64,
    /// Fraction of interior coarse tiles whose 80th percentile sits at least
    /// 8 gray levels below a linear plane fitted to the page's brightest tiles.
    pub sub_paper_plate_tile_fraction: f64,
}

impl BilevelTonalEvidence {
    /// Returns whether the source raster carries enough coherent non-edge tonal
    /// structure that converting it to 1-bit bilevel destroys image data.
    ///
    /// Requires a 2-of-3 quorum across the three orthogonal signals:
    /// - low-gradient interior midtones (`rawLGM`, catches smooth plates & shading)
    /// - coherent interior binarization residual (`cohRes`, catches palimpsests,
    ///   faded ink, and grainy/screened photos)
    /// - bounded sub-paper plate enclosure (`pltT8`, catches light-parchment
    ///   plates and framed photographs)
    pub fn requires_tonal_preservation(self) -> bool {
        let signals = usize::from(
            self.low_gradient_midtone_fraction >= TONAL_PRESERVATION_MIN_LOW_GRADIENT_MIDTONE,
        ) + usize::from(
            self.coherent_binarization_residual_fraction
                >= TONAL_PRESERVATION_MIN_COHERENT_RESIDUAL,
        ) + usize::from(
            self.sub_paper_plate_tile_fraction >= TONAL_PRESERVATION_MIN_SUB_PAPER_PLATE,
        );
        signals >= 2
    }
}

/// Computes the page-relative `[mid_low, mid_high]` gray band used for
/// low-gradient interior midtone detection, derived from the 4% inset interior.
pub fn low_gradient_midtone_band(gray: &GrayImage) -> Option<(u8, u8)> {
    let width = gray.width();
    let height = gray.height();
    if width < 4 || height < 4 {
        return None;
    }
    let inset_x = ((width as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(width / 4);
    let inset_y = ((height as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(height / 4);
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    let x_end = width - inset_x;
    let mut total = 0usize;
    for y in inset_y..height - inset_y {
        let slice = &gray.row(y)[inset_x..x_end];
        total += slice.len();
        let chunks = slice.chunks_exact(8);
        let remainder = chunks.remainder();
        for c in chunks {
            h0[c[0] as usize] += 1;
            h1[c[1] as usize] += 1;
            h2[c[2] as usize] += 1;
            h3[c[3] as usize] += 1;
            h0[c[4] as usize] += 1;
            h1[c[5] as usize] += 1;
            h2[c[6] as usize] += 1;
            h3[c[7] as usize] += 1;
        }
        for &v in remainder {
            h0[v as usize] += 1;
        }
    }
    if total == 0 {
        return None;
    }
    let mut histogram = [0usize; 256];
    for i in 0..256 {
        histogram[i] = h0[i] as usize + h1[i] as usize + h2[i] as usize + h3[i] as usize;
    }
    let total_u64 = total as u64;
    let p02 = percentile_from_histogram(&histogram, ((total_u64 * 2) / 100) as usize);
    let p92 = percentile_from_histogram(
        &histogram,
        ((total_u64 * 92).saturating_sub(1) / 100) as usize,
    );
    if p92 <= LOW_GRADIENT_MIDTONE_PAPER_MARGIN {
        return None;
    }
    let mid_high = p92 - LOW_GRADIENT_MIDTONE_PAPER_MARGIN;
    let mid_low = p02.saturating_add(LOW_GRADIENT_MIDTONE_INK_MARGIN);
    (mid_low < mid_high).then_some((mid_low, mid_high))
}

/// Measures the fraction of inset interior pixels falling inside an explicit
/// `(mid_low, mid_high)` gray band with low 1-pixel gradient. Passing the
/// source's band when measuring a cropped output prevents a pixel-preserving
/// surround crop from shifting the paper reference and looking like tone loss.
pub fn low_gradient_midtone_fraction_in_band(gray: &GrayImage, mid_low: u8, mid_high: u8) -> f64 {
    if gray.width() < 4 || gray.height() < 4 || mid_low >= mid_high {
        return 0.0;
    }
    let owned;
    let analysis = if gray.width() > 1_000 {
        let target_w = 800usize;
        let target_h = ((gray.height() as f64 * target_w as f64 / gray.width() as f64).round()
            as usize)
            .max(16);
        owned = gray.downscale_to_dimensions(target_w, target_h);
        &owned
    } else {
        gray
    };
    let width = analysis.width();
    let height = analysis.height();
    let inset_x = ((width as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(width / 4);
    let inset_y = ((height as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(height / 4);
    let mut hits = 0usize;
    let mut total = 0usize;
    for y in inset_y..height - inset_y {
        for x in inset_x..width - inset_x {
            total += 1;
            let value = analysis.get(x, y);
            if value < mid_low || value > mid_high {
                continue;
            }
            let dx = value.abs_diff(analysis.get(x - 1, y));
            let dy = value.abs_diff(analysis.get(x, y - 1));
            if dx.max(dy) < LOW_GRADIENT_MIDTONE_MAX_DIFF {
                hits += 1;
            }
        }
    }
    hits as f64 / total.max(1) as f64
}

/// Computes the binary mask of pixels that lie strictly between the page's dark
/// ink tail (`p02`) and bright paper reference (`p92`) with low local gradient.
///
/// On printed text (including uniform gray or yellowed paper stock), midtone
/// pixels appear almost exclusively along 1–2 px antialiased glyph edges where
/// the local gradient is high. On a photographic or parchment plate, midtone
/// pixels fill 2D interiors with low local gradient even when dense handwriting
/// or palimpsest script crosses the plate.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `base_x >= 1` and
/// `base_x + 32 <= curr.len().min(prev.len())`.
unsafe fn low_gradient_midtone_word_avx2(
    curr: &[u8],
    prev: &[u8],
    base_x: usize,
    mid_low: u8,
    mid_high: u8,
) -> u32 {
    use core::arch::x86_64::{
        _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256,
        _mm256_max_epu8, _mm256_min_epu8, _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8,
        _mm256_subs_epu8, _mm256_xor_si256,
    };
    let cp = curr.as_ptr();
    let pp = prev.as_ptr();
    let v = _mm256_loadu_si256(cp.add(base_x).cast());
    let v_left = _mm256_loadu_si256(cp.add(base_x - 1).cast());
    let v_up = _mm256_loadu_si256(pp.add(base_x).cast());
    let v_lo = _mm256_set1_epi8(mid_low as i8);
    let v_hi = _mm256_set1_epi8(mid_high as i8);
    let sign = _mm256_set1_epi8(0x80u8 as i8);
    let v_max_diff_s = _mm256_set1_epi8((LOW_GRADIENT_MIDTONE_MAX_DIFF ^ 0x80) as i8);

    let in_band = _mm256_and_si256(
        _mm256_cmpeq_epi8(_mm256_max_epu8(v, v_lo), v),
        _mm256_cmpeq_epi8(_mm256_min_epu8(v, v_hi), v),
    );
    let dx = _mm256_or_si256(_mm256_subs_epu8(v, v_left), _mm256_subs_epu8(v_left, v));
    let dy = _mm256_or_si256(_mm256_subs_epu8(v, v_up), _mm256_subs_epu8(v_up, v));
    let grad = _mm256_max_epu8(dx, dy);
    let grad_ok = _mm256_cmpgt_epi8(v_max_diff_s, _mm256_xor_si256(grad, sign));
    (_mm256_movemask_epi8(_mm256_and_si256(in_band, grad_ok)) as u32).reverse_bits()
}

pub(crate) fn low_gradient_midtone_mask(gray: &GrayImage) -> BinaryImage {
    let width = gray.width();
    let height = gray.height();
    let Some((mid_low, mid_high)) = low_gradient_midtone_band(gray) else {
        return BinaryImage::new(width, height);
    };
    let inset_x = ((width as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(width / 4);
    let inset_y = ((height as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(height / 4);
    let x_end = width.saturating_sub(inset_x);
    let y_end = height.saturating_sub(inset_y);
    if inset_x >= x_end || inset_y >= y_end {
        return BinaryImage::new(width, height);
    }
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    BinaryImage::from_row_words(width, height, |y, row_words| {
        if y < inset_y || y >= y_end {
            return;
        }
        let curr = gray.row(y);
        let prev = gray.row(y - 1);
        let first_word = inset_x / 32;
        let last_word = x_end.div_ceil(32);
        for (word_idx, dst_word) in row_words
            .iter_mut()
            .enumerate()
            .take(last_word)
            .skip(first_word)
        {
            let base_x = word_idx * 32;
            let bit_start = inset_x.saturating_sub(base_x);
            let bit_end = (x_end - base_x).min(32);
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            let cand_mask: u32 = if bit_start == 0 && bit_end == 32 {
                use core::arch::wasm32::{
                    i8x16_bitmask, u8x16_ge, u8x16_le, u8x16_splat, v128, v128_and, v128_load,
                };
                let v_lo = u8x16_splat(mid_low);
                let v_hi = u8x16_splat(mid_high);
                let ptr = curr.as_ptr();
                // SAFETY: `base_x + 32 <= x_end <= width`.
                let (m0, m1) = unsafe {
                    let lo = v128_load(ptr.add(base_x).cast::<v128>());
                    let hi = v128_load(ptr.add(base_x + 16).cast::<v128>());
                    (
                        i8x16_bitmask(v128_and(u8x16_ge(lo, v_lo), u8x16_le(lo, v_hi))),
                        i8x16_bitmask(v128_and(u8x16_ge(hi, v_lo), u8x16_le(hi, v_hi))),
                    )
                };
                (u32::from(m0.reverse_bits()) << 16) | u32::from(m1.reverse_bits())
            } else {
                u32::MAX
            };
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                if cand_mask == 0 {
                    continue;
                }
                if bit_start == 0 && bit_end == 32 {
                    let mut word = 0u32;
                    let mut rem = cand_mask;
                    while rem != 0 {
                        let bit = rem.leading_zeros() as usize;
                        rem &= !(1u32 << (31 - bit));
                        let x = base_x + bit;
                        let value = curr[x];
                        let dx = value.abs_diff(curr[x - 1]);
                        let dy = value.abs_diff(prev[x]);
                        if dx.max(dy) < LOW_GRADIENT_MIDTONE_MAX_DIFF {
                            word |= 1u32 << (31 - bit);
                        }
                    }
                    *dst_word = word;
                    continue;
                }
            }
            #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
            if bit_start == 0 && bit_end == 32 {
                use core::arch::aarch64::{
                    vabdq_u8, vandq_u8, vcgeq_u8, vcleq_u8, vcltq_u8, vdupq_n_u8, vgetq_lane_u32,
                    vld1q_u8, vmaxq_u8, vpaddq_u8, vreinterpretq_u32_u8,
                };
                const BIT_WEIGHTS: [u8; 16] =
                    [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
                let cp = curr.as_ptr();
                let pp = prev.as_ptr();
                // SAFETY: `bit_start == 0` implies `base_x >= inset_x >= 1`, and
                // `bit_end == 32` implies `base_x + 32 <= x_end <= width`.
                *dst_word = unsafe {
                    let v_lo = vdupq_n_u8(mid_low);
                    let v_hi = vdupq_n_u8(mid_high);
                    let v_max_diff = vdupq_n_u8(LOW_GRADIENT_MIDTONE_MAX_DIFF);
                    let weights = vld1q_u8(BIT_WEIGHTS.as_ptr());

                    let v0 = vld1q_u8(cp.add(base_x));
                    let v0_l = vld1q_u8(cp.add(base_x - 1));
                    let v0_u = vld1q_u8(pp.add(base_x));
                    let ok0 = vandq_u8(
                        vandq_u8(vcgeq_u8(v0, v_lo), vcleq_u8(v0, v_hi)),
                        vcltq_u8(vmaxq_u8(vabdq_u8(v0, v0_l), vabdq_u8(v0, v0_u)), v_max_diff),
                    );

                    let v1 = vld1q_u8(cp.add(base_x + 16));
                    let v1_l = vld1q_u8(cp.add(base_x + 15));
                    let v1_u = vld1q_u8(pp.add(base_x + 16));
                    let ok1 = vandq_u8(
                        vandq_u8(vcgeq_u8(v1, v_lo), vcleq_u8(v1, v_hi)),
                        vcltq_u8(vmaxq_u8(vabdq_u8(v1, v1_l), vabdq_u8(v1, v1_u)), v_max_diff),
                    );

                    let p1 = vpaddq_u8(vandq_u8(ok0, weights), vandq_u8(ok1, weights));
                    let p2 = vpaddq_u8(p1, p1);
                    let p3 = vpaddq_u8(p2, p2);
                    u32::from_be(vgetq_lane_u32::<0>(vreinterpretq_u32_u8(p3)))
                };
                continue;
            }
            #[cfg(target_arch = "x86_64")]
            if has_avx2 && bit_start == 0 && bit_end == 32 {
                // SAFETY: `has_avx2` verified AVX2 support, `base_x >= inset_x >= 1`,
                // and `base_x + 32 <= x_end <= width`.
                *dst_word = unsafe {
                    low_gradient_midtone_word_avx2(curr, prev, base_x, mid_low, mid_high)
                };
                continue;
            }
            let mut word = 0u32;
            for bit in bit_start..bit_end {
                let x = base_x + bit;
                let value = curr[x];
                if value >= mid_low && value <= mid_high {
                    let dx = value.abs_diff(curr[x - 1]);
                    let dy = value.abs_diff(prev[x]);
                    if dx.max(dy) < LOW_GRADIENT_MIDTONE_MAX_DIFF {
                        word |= 1u32 << (31 - bit);
                    }
                }
            }
            *dst_word = word;
        }
    })
}

/// Measures all three classifier-independent tonal-preservation signals on a
/// grayscale leaf. Large rasters are downscaled to analysis scale (~800 px wide)
/// so thresholds stay scale-invariant whether called from the 150 DPI analysis
/// pipeline or directly on a 300 DPI harness/audit image.
pub fn measure_bilevel_tonal_evidence(gray: &GrayImage) -> BilevelTonalEvidence {
    if gray.width() < 16 || gray.height() < 16 {
        return BilevelTonalEvidence::default();
    }
    let owned;
    let analysis = if gray.width() > 1_000 {
        let target_w = 800usize;
        let target_h = ((gray.height() as f64 * target_w as f64 / gray.width() as f64).round()
            as usize)
            .max(16);
        owned = gray.downscale_to_dimensions(target_w, target_h);
        &owned
    } else {
        gray
    };
    let lgm_mask = low_gradient_midtone_mask(analysis);
    let inset_x = ((analysis.width() as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(analysis.width() / 4);
    let inset_y = ((analysis.height() as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(analysis.height() / 4);
    let interior_pixels = (analysis.width() - 2 * inset_x)
        .saturating_mul(analysis.height() - 2 * inset_y)
        .max(1);
    let low_gradient_midtone_fraction = lgm_mask.count_black() as f64 / interior_pixels as f64;
    let coherent_binarization_residual_fraction = coherent_binarization_residual(analysis);
    let sub_paper_plate_tile_fraction = sub_paper_plate_deficit_fraction(analysis);
    BilevelTonalEvidence {
        low_gradient_midtone_fraction,
        coherent_binarization_residual_fraction,
        sub_paper_plate_tile_fraction,
    }
}

/// Detects bounded sub-paper tonal plates (such as light-parchment manuscript
/// facsimiles whose background is only 10–30 gray levels below the page paper)
/// by fitting a linear paper plane to the brightest coarse tiles and keeping
/// large, interior 2D deficit components corroborated by low-gradient midtones.
pub(crate) fn detect_bounded_tonal_plate_mask(gray: &GrayImage) -> BinaryImage {
    let width = gray.width();
    let height = gray.height();
    let mut output = BinaryImage::new(width, height);
    if width < 64 || height < 64 {
        return output;
    }
    let Some((tile_edge, deficit_grid)) = compute_sub_paper_deficit_grid(gray) else {
        return output;
    };
    let cols = deficit_grid.width();
    let rows = deficit_grid.height();
    if cols < 6 || rows < 6 {
        return output;
    }
    if deficit_grid.count_black() == 0 {
        return output;
    }
    let lgm_mask = low_gradient_midtone_mask(gray);
    let total_tiles = cols.saturating_mul(rows).max(1) as f64;
    let components = ComponentMap::from_binary(&deficit_grid);
    for component in components.components() {
        // Reject components attached to any outer leaf edge (binding-fold
        // smears, scanner rails, edge falloff, or full-bleed gradients that
        // already belong to the halftone/continuous-tone detector).
        let attached_to_edge = component.left == 0
            || component.top == 0
            || component.right + 1 == cols
            || component.bottom + 1 == rows;
        if attached_to_edge {
            continue;
        }
        let comp_w = component.right - component.left + 1;
        let comp_h = component.bottom - component.top + 1;
        if (component.area as f64 / total_tiles) < SUB_PAPER_PLATE_MIN_AREA_FRACTION
            || (comp_w as f64 / cols as f64) < SUB_PAPER_PLATE_MIN_WIDTH_FRACTION
            || (comp_h as f64 / rows as f64) < SUB_PAPER_PLATE_MIN_HEIGHT_FRACTION
            || comp_w < 4
            || comp_h < 4
        {
            continue;
        }
        // Reject thin gutter-like strips even on narrow pages.
        if comp_h > comp_w.saturating_mul(6) || comp_w > comp_h.saturating_mul(6) {
            continue;
        }
        // Verify that the deficit component actually contains low-gradient
        // interior midtones rather than pure black ink or high-contrast edges.
        let mut comp_pixels = 0usize;
        let mut comp_lgm = 0usize;
        for ty in component.top..=component.bottom {
            for tx in component.left..=component.right {
                if components.label_at(tx, ty) != component.label {
                    continue;
                }
                let x0 = tx * tile_edge;
                let y0 = ty * tile_edge;
                let x1 = (x0 + tile_edge).min(width);
                let y1 = (y0 + tile_edge).min(height);
                for y in y0..y1 {
                    for x in x0..x1 {
                        comp_pixels += 1;
                        comp_lgm += usize::from(lgm_mask.get(x, y));
                    }
                }
            }
        }
        if comp_pixels == 0
            || (comp_lgm as f64 / comp_pixels as f64) < COMPONENT_MIN_LOW_GRADIENT_MIDTONE_FRACTION
        {
            continue;
        }
        // Emit the retained component tiles onto the pixel mask.
        for ty in component.top..=component.bottom {
            for tx in component.left..=component.right {
                if components.label_at(tx, ty) != component.label {
                    continue;
                }
                let x0 = tx * tile_edge;
                let y0 = ty * tile_edge;
                let x1 = (x0 + tile_edge).min(width);
                let y1 = (y0 + tile_edge).min(height);
                for y in y0..y1 {
                    for x in x0..x1 {
                        output.set(x, y, true);
                    }
                }
            }
        }
    }
    output
}

/// Minimum low-gradient midtone fraction strictly inside the Otsu valley
/// `[dark_mean + 20, light_mean - 25]` (on raw or coarse-normalized gray) for
/// a full-bleed page with no white margins to qualify as a tonal plate rather
/// than an aged or shaded printed text sheet.
const FULL_BLEED_VALLEY_MIN_FRACTION: f64 = 0.045;
const FULL_BLEED_VALLEY_MIN_CELLS: usize = 6;

/// Computes the binary mask of low-gradient interior pixels strictly inside
/// the valley between the Otsu dark (ink) and light (paper) class means
/// (`[dark_mean + 20, light_mean - 25]`).
///
/// Unlike `low_gradient_midtone_mask` (which anchors its ceiling at `p92 - 12`
/// to catch bounded light-parchment plates surrounded by bright white margins),
/// this valley band never slices into a unimodal aged or shaded paper peak.
pub(crate) fn valley_low_gradient_midtone_mask(gray: &GrayImage) -> BinaryImage {
    let width = gray.width();
    let height = gray.height();
    if width < 4 || height < 4 {
        return BinaryImage::new(width, height);
    }
    let inset_x = ((width as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(width / 4);
    let inset_y = ((height as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(height / 4);
    let x_end = width.saturating_sub(inset_x);
    let y_end = height.saturating_sub(inset_y);
    if inset_x >= x_end || inset_y >= y_end {
        return BinaryImage::new(width, height);
    }
    let mut histogram = [0u64; 256];
    for y in inset_y..y_end {
        for &v in &gray.row(y)[inset_x..x_end] {
            histogram[usize::from(v)] += 1;
        }
    }
    let threshold = otsu_from_histogram(&histogram);
    let (mut dark_sum, mut dark_count, mut light_sum, mut light_count) = (0.0, 0u64, 0.0, 0u64);
    for (level, &count) in histogram.iter().enumerate() {
        if level < usize::from(threshold) {
            dark_sum += level as f64 * count as f64;
            dark_count += count;
        } else {
            light_sum += level as f64 * count as f64;
            light_count += count;
        }
    }
    if dark_count == 0 || light_count == 0 {
        return BinaryImage::new(width, height);
    }
    let dark_mean = dark_sum / dark_count as f64;
    let light_mean = light_sum / light_count as f64;
    let mid_low = (dark_mean + 20.0).round().clamp(0.0, 255.0) as u8;
    let mid_high = (light_mean - 25.0).round().clamp(0.0, 255.0) as u8;
    if mid_low >= mid_high {
        return BinaryImage::new(width, height);
    }
    BinaryImage::from_row_words(width, height, |y, row_words| {
        if y < inset_y || y >= y_end {
            return;
        }
        let curr = gray.row(y);
        let prev = gray.row(y - 1);
        let first_word = inset_x / 32;
        let last_word = x_end.div_ceil(32);
        for (word_idx, dst_word) in row_words
            .iter_mut()
            .enumerate()
            .take(last_word)
            .skip(first_word)
        {
            let base_x = word_idx * 32;
            let bit_start = inset_x.saturating_sub(base_x);
            let bit_end = (x_end - base_x).min(32);
            let mut word = 0u32;
            for bit in bit_start..bit_end {
                let x = base_x + bit;
                let value = curr[x];
                if value >= mid_low && value <= mid_high {
                    let dx = value.abs_diff(curr[x - 1]);
                    let dy = value.abs_diff(prev[x]);
                    if dx.max(dy) < LOW_GRADIENT_MIDTONE_MAX_DIFF {
                        word |= 1u32 << (31 - bit);
                    }
                }
            }
            *dst_word = word;
        }
    })
}

fn interior_grid_covered_cells(mask: &BinaryImage, min_cell_percent: usize) -> usize {
    let (width, height) = (mask.width(), mask.height());
    let inset_x = ((width as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(width / 4);
    let inset_y = ((height as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(height / 4);
    let inner_w = width - 2 * inset_x;
    let inner_h = height - 2 * inset_y;
    let mut covered_cells = 0usize;
    for gy in 0..4usize {
        let y0 = inset_y + gy * inner_h / 4;
        let y1 = inset_y + (gy + 1) * inner_h / 4;
        for gx in 0..4usize {
            let x0 = inset_x + gx * inner_w / 4;
            let x1 = inset_x + (gx + 1) * inner_w / 4;
            let mut hits = 0usize;
            let mut total = 0usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    total += 1;
                    hits += usize::from(mask.get(x, y));
                }
            }
            if total > 0 && hits * 100 >= total * min_cell_percent {
                covered_cells += 1;
            }
        }
    }
    covered_cells
}

/// Detects full-bleed or tightly cropped tonal plates (e.g. a manuscript plate
/// whose white book margins were trimmed away) when neither the halftone
/// detector nor `detect_bounded_tonal_plate_mask` found a bounded region.
///
/// Requires both strong low-gradient interior midtones (`>= 0.12`) and
/// spatially coherent binarization residual (`>= 0.025`), broad 2D coverage
/// across at least 10 of 16 interior grid cells, and genuine Otsu-valley
/// midtone support (`>= 0.045` across at least 6 interior cells on either raw
/// or coarse-normalized gray) so aged/mottled paper on printed text pages is
/// never mistaken for a full-bleed tonal plate.
pub(crate) fn detect_full_bleed_tonal_plate_mask(gray: &GrayImage) -> BinaryImage {
    let width = gray.width();
    let height = gray.height();
    if width < 200 || height < 200 {
        return BinaryImage::new(width, height);
    }
    let owned;
    let analysis = if width > 1_000 {
        let target_w = 800usize;
        let target_h = ((height as f64 * target_w as f64 / width as f64).round() as usize).max(16);
        owned = gray.downscale_to_dimensions(target_w, target_h);
        &owned
    } else {
        gray
    };
    let analysis_lgm_mask = low_gradient_midtone_mask(analysis);
    let analysis_inset_x = ((analysis.width() as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(analysis.width() / 4);
    let analysis_inset_y = ((analysis.height() as f64 * INTERIOR_INSET_FRACTION).round() as usize)
        .max(1)
        .min(analysis.height() / 4);
    let interior_pixels = (analysis.width() - 2 * analysis_inset_x)
        .saturating_mul(analysis.height() - 2 * analysis_inset_y)
        .max(1);
    let low_gradient_midtone_fraction =
        analysis_lgm_mask.count_black() as f64 / interior_pixels as f64;
    if low_gradient_midtone_fraction < 0.12 {
        return BinaryImage::new(width, height);
    }
    let (norm, coherent_residual) = coarse_norm_and_coherent_residual(analysis);
    if coherent_residual < TONAL_PRESERVATION_MIN_COHERENT_RESIDUAL {
        return BinaryImage::new(width, height);
    }
    let raw_valley = valley_low_gradient_midtone_mask(analysis);
    let norm_valley = valley_low_gradient_midtone_mask(&norm);
    let raw_valley_ok = raw_valley.count_black() as f64 / interior_pixels as f64
        >= FULL_BLEED_VALLEY_MIN_FRACTION
        && interior_grid_covered_cells(&raw_valley, 3) >= FULL_BLEED_VALLEY_MIN_CELLS;
    let norm_valley_ok = norm_valley.count_black() as f64 / interior_pixels as f64
        >= FULL_BLEED_VALLEY_MIN_FRACTION
        && interior_grid_covered_cells(&norm_valley, 3) >= FULL_BLEED_VALLEY_MIN_CELLS;
    if !raw_valley_ok && !norm_valley_ok {
        return BinaryImage::new(width, height);
    }
    let lgm_mask = if width > 1_000 {
        low_gradient_midtone_mask(gray)
    } else {
        analysis_lgm_mask
    };
    if interior_grid_covered_cells(&lgm_mask, 5) < 10 {
        return BinaryImage::new(width, height);
    }
    BinaryImage::from_fn_parallel(width, height, |_, _| true)
}

fn sub_paper_plate_deficit_fraction(gray: &GrayImage) -> f64 {
    let Some((_tile_edge, deficit_grid)) = compute_sub_paper_deficit_grid(gray) else {
        return 0.0;
    };
    let cols = deficit_grid.width();
    let rows = deficit_grid.height();
    if cols <= 4 || rows <= 4 {
        return 0.0;
    }
    let mut count = 0usize;
    let total = (cols - 4).saturating_mul(rows - 4).max(1);
    for ty in 2..rows - 2 {
        for tx in 2..cols - 2 {
            count += usize::from(deficit_grid.get(tx, ty));
        }
    }
    count as f64 / total as f64
}

fn compute_sub_paper_deficit_grid(gray: &GrayImage) -> Option<(usize, BinaryImage)> {
    let width = gray.width();
    let height = gray.height();
    let tile_edge = (width.min(height) / 50).clamp(8, 24);
    let cols = width.div_ceil(tile_edge);
    let rows = height.div_ceil(tile_edge);
    if cols < 4 || rows < 4 {
        return None;
    }
    let mut tp80 = vec![0.0_f64; cols * rows];
    for ty in 0..rows {
        let y0 = ty * tile_edge;
        let y1 = (y0 + tile_edge).min(height);
        for tx in 0..cols {
            let x0 = tx * tile_edge;
            let x1 = (x0 + tile_edge).min(width);
            let mut histogram = [0usize; 256];
            let mut count = 0usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    histogram[usize::from(gray.get(x, y))] += 1;
                    count += 1;
                }
            }
            let p80 = percentile_from_histogram(
                &histogram,
                count.saturating_mul(80).saturating_sub(1) / 100,
            );
            tp80[ty * cols + tx] = f64::from(p80);
        }
    }
    let mut sorted = tp80.clone();
    sorted.sort_by(f64::total_cmp);
    let bright_threshold = sorted[sorted.len().saturating_mul(60) / 100];

    // Fit plane z = c0 + c1 * u + c2 * v to the brightest 40% of tiles via 3x3
    // normal equations.
    let mut ata = [[0.0_f64; 3]; 3];
    let mut atb = [0.0_f64; 3];
    for ty in 0..rows {
        let v = (ty * tile_edge) as f64 / height.max(1) as f64;
        for tx in 0..cols {
            let z = tp80[ty * cols + tx];
            if z < bright_threshold {
                continue;
            }
            let u = (tx * tile_edge) as f64 / width.max(1) as f64;
            let row = [1.0, u, v];
            for r in 0..3 {
                atb[r] += row[r] * z;
                for c in 0..3 {
                    ata[r][c] += row[r] * row[c];
                }
            }
        }
    }
    let coef = solve_3x3(ata, atb).unwrap_or([bright_threshold, 0.0, 0.0]);
    let mut deficit = BinaryImage::new(cols, rows);
    for ty in 0..rows {
        let v = (ty * tile_edge) as f64 / height.max(1) as f64;
        for tx in 0..cols {
            let u = (tx * tile_edge) as f64 / width.max(1) as f64;
            let expected = coef[0] + coef[1] * u + coef[2] * v;
            if expected - tp80[ty * cols + tx] >= SUB_PAPER_PLATE_MIN_DEFICIT {
                deficit.set(tx, ty, true);
            }
        }
    }
    Some((tile_edge, deficit))
}

fn coherent_binarization_residual(gray: &GrayImage) -> f64 {
    coarse_norm_and_coherent_residual(gray).1
}

fn coarse_norm_and_coherent_residual(gray: &GrayImage) -> (GrayImage, f64) {
    let width = gray.width();
    let height = gray.height();
    if width < 8 || height < 8 {
        return (GrayImage::new(width, height, 255), 0.0);
    }
    // Coarse paper surface estimate: downscale by 8, morphological max filter
    // (radius 3 -> 7x7), smooth with box blur (radius 5), bilinear upscale.
    let small_w = (width / 8).max(8);
    let small_h = (height / 8).max(8);
    let small = gray.downscale_to_dimensions(small_w, small_h);
    // In scan_primitives, `erode_gray` computes local maximum (bright dilation).
    let closed_bg = erode_gray(&small, 3, 3);
    let smooth_bg = box_mean_gray(&closed_bg, 5);
    let bg = upscale_bilinear_gray(&smooth_bg, width, height);

    let mut norm = GrayImage::new(width, height, 255);
    let mut histogram = [0u64; 256];
    for y in 0..height {
        for x in 0..width {
            let bg_val = f64::from(bg.get(x, y)).max(32.0);
            let value = (f64::from(gray.get(x, y)) * (255.0 / bg_val))
                .round()
                .clamp(0.0, 255.0) as u8;
            norm.set(x, y, value);
            histogram[usize::from(value)] += 1;
        }
    }
    let threshold = otsu_from_histogram(&histogram);
    let mut dark_sum = 0.0_f64;
    let mut dark_count = 0u64;
    let mut light_sum = 0.0_f64;
    let mut light_count = 0u64;
    for (level, &count) in histogram.iter().enumerate() {
        if level < usize::from(threshold) {
            dark_sum += level as f64 * count as f64;
            dark_count += count;
        } else {
            light_sum += level as f64 * count as f64;
            light_count += count;
        }
    }
    let dark_mean = if dark_count > 0 {
        dark_sum / dark_count as f64
    } else {
        0.0
    };
    let light_mean = if light_count > 0 {
        light_sum / light_count as f64
    } else {
        255.0
    };

    let bw = BinaryImage::from_fn_parallel(width, height, |x, y| norm.get(x, y) < threshold);
    let dilated = dilate(&bw, 2, 2);
    let eroded = erode(&bw, 2, 2);
    let mut interior = BinaryImage::new(width, height);
    let mut integral = vec![0.0_f64; (width + 1) * (height + 1)];
    for y in 0..height {
        let mut row_sum = 0.0_f64;
        for x in 0..width {
            let is_edge = dilated.get(x, y) != eroded.get(x, y);
            let residual = if is_edge {
                0.0
            } else {
                interior.set(x, y, true);
                let rec = if bw.get(x, y) { dark_mean } else { light_mean };
                f64::from(norm.get(x, y)) - rec
            };
            row_sum += residual;
            integral[(y + 1) * (width + 1) + x + 1] = integral[y * (width + 1) + x + 1] + row_sum;
        }
    }

    let mut coherent = 0usize;
    let total = width.saturating_mul(height).max(1);
    for y in 0..height {
        let y0 = y.saturating_sub(2);
        let y1 = (y + 3).min(height);
        for x in 0..width {
            if !interior.get(x, y) {
                continue;
            }
            let x0 = x.saturating_sub(2);
            let x1 = (x + 3).min(width);
            let sum = integral[y1 * (width + 1) + x1] + integral[y0 * (width + 1) + x0]
                - integral[y0 * (width + 1) + x1]
                - integral[y1 * (width + 1) + x0];
            let area = ((x1 - x0) * (y1 - y0)).max(1) as f64;
            if (sum / area).abs() > COHERENT_RESIDUAL_MIN_DELTA {
                coherent += 1;
            }
        }
    }
    (norm, coherent as f64 / total as f64)
}

fn box_mean_gray(image: &GrayImage, radius: usize) -> GrayImage {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 || radius == 0 {
        return image.clone();
    }
    let mut integral = vec![0u64; (width + 1) * (height + 1)];
    for y in 0..height {
        let mut row_sum = 0u64;
        for x in 0..width {
            row_sum += u64::from(image.get(x, y));
            integral[(y + 1) * (width + 1) + x + 1] = integral[y * (width + 1) + x + 1] + row_sum;
        }
    }
    let mut output = GrayImage::new(width, height, 0);
    for y in 0..height {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(height);
        for x in 0..width {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(width);
            let sum = integral[y1 * (width + 1) + x1] + integral[y0 * (width + 1) + x0]
                - integral[y0 * (width + 1) + x1]
                - integral[y1 * (width + 1) + x0];
            let count = ((x1 - x0) * (y1 - y0)).max(1) as u64;
            output.set(x, y, (sum / count) as u8);
        }
    }
    output
}

fn upscale_bilinear_gray(source: &GrayImage, target_w: usize, target_h: usize) -> GrayImage {
    let src_w = source.width();
    let src_h = source.height();
    if src_w == 0 || src_h == 0 {
        return GrayImage::new(target_w, target_h, 255);
    }
    let mut output = GrayImage::new(target_w, target_h, 255);
    let scale_x = src_w as f64 / target_w.max(1) as f64;
    let scale_y = src_h as f64 / target_h.max(1) as f64;
    for y in 0..target_h {
        let fy = ((y as f64 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = fy - y0 as f64;
        for x in 0..target_w {
            let fx = ((x as f64 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = fx - x0 as f64;
            let v00 = f64::from(source.get(x0, y0));
            let v10 = f64::from(source.get(x1, y0));
            let v01 = f64::from(source.get(x0, y1));
            let v11 = f64::from(source.get(x1, y1));
            let top = v00 + (v10 - v00) * wx;
            let bottom = v01 + (v11 - v01) * wx;
            output.set(
                x,
                y,
                (top + (bottom - top) * wy).round().clamp(0.0, 255.0) as u8,
            );
        }
    }
    output
}

fn solve_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut pivot_row = col;
        let mut best = a[col][col].abs();
        for (r, row) in a.iter().enumerate().skip(col + 1) {
            if row[col].abs() > best {
                best = row[col].abs();
                pivot_row = r;
            }
        }
        if best < 1e-12 {
            return None;
        }
        a.swap(col, pivot_row);
        b.swap(col, pivot_row);
        let coefficients = a[col];
        for r in (col + 1)..3 {
            let factor = a[r][col] / coefficients[col];
            for (value, &coefficient) in a[r][col..].iter_mut().zip(&coefficients[col..]) {
                *value -= factor * coefficient;
            }
            b[r] -= factor * b[col];
        }
    }
    let mut x = [0.0; 3];
    for r in (0..3).rev() {
        let mut sum = b[r];
        for (c, &xc) in x.iter().enumerate().skip(r + 1) {
            sum -= a[r][c] * xc;
        }
        x[r] = sum / a[r][r];
    }
    Some(x)
}

fn percentile_from_histogram(histogram: &[usize; 256], rank: usize) -> u8 {
    let mut cumulative = 0usize;
    for (value, &frequency) in histogram.iter().enumerate() {
        cumulative += frequency;
        if cumulative > rank {
            return value as u8;
        }
    }
    255
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_text_page(paper: u8, gradient: i16) -> GrayImage {
        let mut image = GrayImage::new(400, 560, paper);
        for y in 0..image.height() {
            let delta = ((y as f64 / image.height() as f64) * f64::from(gradient)).round() as i16;
            let bg = (i16::from(paper) - delta).clamp(0, 255) as u8;
            for x in 0..image.width() {
                image.set(x, y, bg);
            }
        }
        for line in 0..16 {
            let top = 48 + line * 28;
            for glyph in 0..24 {
                let left = 36 + glyph * 13;
                for y in top..top + 10 {
                    for x in left..left + 7 {
                        if x < left + 2 || y < top + 2 || y >= top + 8 {
                            image.set(x, y, 24);
                        }
                    }
                }
            }
        }
        image
    }

    #[test]
    fn clean_and_uniform_gray_text_pages_do_not_require_tonal_preservation() {
        for (paper, gradient) in [(252, 0), (195, 0), (242, 24)] {
            let page = draw_text_page(paper, gradient);
            let evidence = measure_bilevel_tonal_evidence(&page);
            assert!(
                !evidence.requires_tonal_preservation(),
                "text page (paper={paper}, grad={gradient}) falsely required tone: {evidence:?}"
            );
            assert_eq!(
                detect_bounded_tonal_plate_mask(&page).count_black(),
                0,
                "text page (paper={paper}, grad={gradient}) should not produce a bounded plate"
            );
        }
    }

    #[test]
    fn light_parchment_manuscript_plate_is_detected_and_owned() {
        let mut page = GrayImage::new(400, 560, 253);
        // Light uniform parchment plate (~22 levels below white page paper)
        // with dense bold handwritten-like strokes inside it.
        for y in 60..480 {
            for x in 40..360 {
                let parchment = 230 + ((x / 17 + y / 23) % 4) as u8;
                page.set(x, y, parchment);
            }
        }
        for line in 0..14 {
            let top = 82 + line * 26;
            for word in 0..12 {
                let left = 58 + word * 23;
                for y in top..top + 12 {
                    for x in left..left + 16 {
                        if y < top + 4 || x < left + 4 || (y >= top + 8 && x >= left + 8) {
                            page.set(x, y, 72);
                        }
                    }
                }
            }
        }
        let evidence = measure_bilevel_tonal_evidence(&page);
        assert!(
            evidence.requires_tonal_preservation(),
            "light-parchment plate must require tonal preservation: {evidence:?}"
        );
        let plate_mask = detect_bounded_tonal_plate_mask(&page);
        let coverage = plate_mask.count_black() as f64 / (page.width() * page.height()) as f64;
        assert!(
            coverage >= 0.40,
            "bounded plate mask should cover the parchment plate, got {coverage:.3}"
        );
    }

    #[test]
    fn palimpsest_manuscript_plate_with_dense_overlapping_strokes_requires_tone() {
        let mut page = GrayImage::new(400, 560, 253);
        // Mottled parchment plate with faint underwriting + darker overwriting.
        for y in 56..492 {
            for x in 36..364 {
                let mottle = 185 + ((x * 5 / 29 + y * 7 / 31) % 45) as u8;
                page.set(x, y, mottle);
            }
        }
        // Horizontal faint underwriting
        for line in 0..18 {
            let y0 = 72 + line * 22;
            for x in 52..348 {
                if (x / 5 + line) % 3 != 0 {
                    for dy in 0..4 {
                        page.set(x, y0 + dy, 152);
                    }
                }
            }
        }
        // Vertical darker overwriting (like Tafel V rotated Arabic over Aramaic)
        for col in 0..16 {
            let x0 = 56 + col * 18;
            for y in 72..472 {
                if (y / 4 + col) % 3 != 0 {
                    for dx in 0..3 {
                        page.set(x0 + dx, y, 96);
                    }
                }
            }
        }
        let evidence = measure_bilevel_tonal_evidence(&page);
        assert!(
            evidence.requires_tonal_preservation(),
            "palimpsest plate must require tonal preservation: {evidence:?}"
        );
        assert!(
            evidence.coherent_binarization_residual_fraction
                >= TONAL_PRESERVATION_MIN_COHERENT_RESIDUAL,
            "palimpsest must show coherent binarization residual: {evidence:?}"
        );
    }

    #[test]
    fn full_bleed_tonal_plate_is_owned_without_white_margins() {
        let mut page = GrayImage::new(400, 560, 210);
        for y in 0..560 {
            for x in 0..400 {
                let mottle = 178 + ((x * 5 / 29 + y * 7 / 31) % 52) as u8;
                page.set(x, y, mottle);
            }
        }
        for line in 0..18 {
            let y0 = 24 + line * 28;
            for x in 18..382 {
                if (x / 5 + line) % 3 != 0 {
                    for dy in 0..4 {
                        page.set(x, y0 + dy, 132);
                    }
                }
            }
        }
        for col in 0..14 {
            let x0 = 24 + col * 26;
            for y in 24..536 {
                if (y / 4 + col) % 3 != 0 {
                    for dx in 0..3 {
                        page.set(x0 + dx, y, 82);
                    }
                }
            }
        }
        let mask = detect_full_bleed_tonal_plate_mask(&page);
        assert_eq!(mask.count_black(), page.width() * page.height());
    }

    #[test]
    fn aged_shaded_printed_book_page_is_not_mistaken_for_a_full_bleed_tonal_plate() {
        // Aged parchment paper (150..186 smooth shading across the leaf) with
        // crisp dark printed text (~50) has high global p92-12 LGM, but its
        // Otsu valley [dark_mean+20, light_mean-25] is nearly empty.
        let mut page = GrayImage::new(400, 560, 170);
        for y in 0..560 {
            for x in 0..400 {
                let shade =
                    152.0 + 34.0 * ((x as f64 / 400.0) * 0.55 + (1.0 - y as f64 / 560.0) * 0.45);
                page.set(x, y, shade.round().clamp(148.0, 188.0) as u8);
            }
        }
        for line in 0..20 {
            let top = 32 + line * 24;
            for glyph in 0..24 {
                let left = 36 + glyph * 13;
                for y in top..top + 10 {
                    for x in left..left + 7 {
                        if x < left + 2 || y < top + 2 || y >= top + 8 {
                            page.set(x, y, 48);
                        }
                    }
                }
            }
        }
        assert_eq!(
            detect_full_bleed_tonal_plate_mask(&page).count_black(),
            0,
            "aged/shaded printed book page must not trigger a full-bleed tonal plate"
        );
    }
}
