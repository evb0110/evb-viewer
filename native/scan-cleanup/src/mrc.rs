use scan_primitives::{
    morphology::{close, dilate, dilate_gray, erode_gray, open, reconstruct_binary},
    threshold::{threshold_local, LocalThreshold},
    BinaryImage, Component, ComponentMap, GrayImage,
};

fn fill_enclosed_holes(mask: &BinaryImage) -> BinaryImage {
    let width = mask.width();
    let height = mask.height();
    if width == 0 || height == 0 {
        return mask.clone();
    }
    let words = mask.words();
    let wpl = mask.words_per_line();
    let mut min_x = width;
    let mut max_x = 0usize;
    let mut min_y = height;
    let mut max_y = 0usize;
    let mut any = false;
    for y in 0..height {
        let row = &words[y * wpl..(y + 1) * wpl];
        let mut row_first: Option<usize> = None;
        let mut row_last = 0usize;
        for (wi, &word) in row.iter().enumerate() {
            if word != 0 {
                if row_first.is_none() {
                    row_first = Some(wi * 32 + word.leading_zeros() as usize);
                }
                row_last = wi * 32 + 31 - word.trailing_zeros() as usize;
            }
        }
        if let Some(first) = row_first {
            if !any {
                min_y = y;
                any = true;
            }
            max_y = y;
            min_x = min_x.min(first);
            max_x = max_x.max(row_last.min(width - 1));
        }
    }
    if !any {
        return mask.clone();
    }

    // Every pixel strictly outside [min_x..=max_x, min_y..=max_y] is white and
    // 4-connected to the image border, so flood-filling exterior white pixels
    // from the perimeter of the 1-pixel expanded box yields the exact same
    // enclosed-hole classification as flooding the full image.
    let bx0 = min_x.saturating_sub(1);
    let by0 = min_y.saturating_sub(1);
    let bx1 = (max_x + 1).min(width - 1);
    let by1 = (max_y + 1).min(height - 1);
    let bw = bx1 - bx0 + 1;
    let bh = by1 - by0 + 1;

    // 0 = unvisited white, 1 = mask black (wall), 2 = visited exterior white.
    let mut state = vec![0u8; bw * bh];
    for ly in 0..bh {
        let sy = by0 + ly;
        let row_words = &words[sy * wpl..(sy + 1) * wpl];
        let dst = &mut state[ly * bw..(ly + 1) * bw];
        let start_word = bx0 / 32;
        let end_word = (bx1 + 1).div_ceil(32);
        for (wi, &src_word) in row_words.iter().enumerate().take(end_word).skip(start_word) {
            let mut word = src_word;
            if word == 0 {
                continue;
            }
            let base_x = wi * 32;
            while word != 0 {
                let bit = word.leading_zeros() as usize;
                word &= !(1u32 << (31 - bit));
                let sx = base_x + bit;
                if sx >= bx0 && sx <= bx1 {
                    dst[sx - bx0] = 1;
                }
            }
        }
    }

    let mut stack: Vec<u32> = Vec::with_capacity((bw + bh) * 2);
    let seed = |idx: usize, state: &mut [u8], stack: &mut Vec<u32>| {
        if state[idx] == 0 {
            state[idx] = 2;
            stack.push(idx as u32);
        }
    };
    let last_row_offset = (bh - 1) * bw;
    for lx in 0..bw {
        seed(lx, &mut state, &mut stack);
        seed(last_row_offset + lx, &mut state, &mut stack);
    }
    for ly in 1..bh.saturating_sub(1) {
        let row_offset = ly * bw;
        seed(row_offset, &mut state, &mut stack);
        seed(row_offset + bw - 1, &mut state, &mut stack);
    }

    let bw_m1 = bw - 1;
    let bh_m1 = bh - 1;
    while let Some(idx_u32) = stack.pop() {
        let idx = idx_u32 as usize;
        let ly = idx / bw;
        let lx = idx - ly * bw;
        if lx > 0 {
            let left = idx - 1;
            if state[left] == 0 {
                state[left] = 2;
                stack.push(left as u32);
            }
        }
        if lx < bw_m1 {
            let right = idx + 1;
            if state[right] == 0 {
                state[right] = 2;
                stack.push(right as u32);
            }
        }
        if ly > 0 {
            let up = idx - bw;
            if state[up] == 0 {
                state[up] = 2;
                stack.push(up as u32);
            }
        }
        if ly < bh_m1 {
            let down = idx + bw;
            if state[down] == 0 {
                state[down] = 2;
                stack.push(down as u32);
            }
        }
    }

    BinaryImage::from_row_words(width, height, |y, row_words| {
        if y < by0 || y > by1 {
            return;
        }
        let ly = y - by0;
        let row_state = &state[ly * bw..(ly + 1) * bw];
        let first_word = bx0 / 32;
        let last_word = (bx1 + 1).div_ceil(32);
        for (wi, dst_word) in row_words
            .iter_mut()
            .enumerate()
            .take(last_word)
            .skip(first_word)
        {
            let base_x = wi * 32;
            let bit_start = bx0.saturating_sub(base_x);
            let bit_end = (bx1 + 1 - base_x).min(32);
            let mut word = 0u32;
            for bit in bit_start..bit_end {
                let lx = base_x + bit - bx0;
                if row_state[lx] != 2 {
                    word |= 1u32 << (31 - bit);
                }
            }
            *dst_word = word;
        }
    })
}

#[inline(always)]
fn pack_even_bits_msb(x: u32) -> u16 {
    let mut v = x & 0xAAAA_AAAA;
    v = (v | (v << 1)) & 0xCCCC_CCCC;
    v = (v | (v << 2)) & 0xF0F0_F0F0;
    v = (v | (v << 4)) & 0xFF00_FF00;
    ((v | (v << 8)) >> 16) as u16
}

fn reduce_rank4(mask: &BinaryImage) -> BinaryImage {
    let width = mask.width().div_ceil(2);
    let height = mask.height().div_ceil(2);
    let src_h = mask.height();
    let src_wpl = mask.words_per_line();
    BinaryImage::from_row_words(width, height, |y, out_row| {
        let sy = y * 2;
        if sy + 1 >= src_h {
            return;
        }
        let r0 = mask.row_words(sy);
        let r1 = mask.row_words(sy + 1);
        for (wi, target) in out_row.iter_mut().enumerate() {
            let s0 = wi * 2;
            let a0 = r0[s0] & r1[s0];
            let hi = pack_even_bits_msb(a0 & (a0 << 1));
            let lo = if s0 + 1 < src_wpl {
                let a1 = r0[s0 + 1] & r1[s0 + 1];
                pack_even_bits_msb(a1 & (a1 << 1))
            } else {
                0
            };
            *target = (u32::from(hi) << 16) | u32::from(lo);
        }
    })
}

fn expand_replicate(mask: &BinaryImage, width: usize, height: usize, factor: usize) -> BinaryImage {
    if mask.width() == 0 || mask.height() == 0 || mask.count_black() == 0 {
        return BinaryImage::new(width, height);
    }
    let mw = mask.width();
    let mh = mask.height();
    let mut out = BinaryImage::new(width, height);
    for sy in 0..mh {
        let row_words = mask.row_words(sy);
        if row_words.iter().all(|&w| w == 0) {
            continue;
        }
        let dy0 = sy * factor;
        let dy1 = if sy + 1 == mh {
            height
        } else {
            ((sy + 1) * factor).min(height)
        };
        if dy0 >= dy1 {
            continue;
        }
        for (wi, &word) in row_words.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.leading_zeros() as usize;
                bits &= !(1u32 << (31 - bit));
                let sx = wi * 32 + bit;
                if sx >= mw {
                    break;
                }
                let dx0 = sx * factor;
                let dx1 = if sx + 1 == mw {
                    width
                } else {
                    ((sx + 1) * factor).min(width)
                };
                if dx0 < dx1 {
                    for dy in dy0..dy1 {
                        out.set_row_range(dy, dx0, dx1);
                    }
                }
            }
        }
    }
    out
}

fn luminance_percentile(image: &GrayImage, numerator: usize, denominator: usize) -> u8 {
    debug_assert!(denominator > 0 && numerator <= denominator);
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    let data = image.data();
    let chunks = data.chunks_exact(8);
    let remainder = chunks.remainder();
    for chunk in chunks {
        let i0 = chunk[0] as usize;
        let i1 = chunk[1] as usize;
        let i2 = chunk[2] as usize;
        let i3 = chunk[3] as usize;
        h0[i0] = h0[i0].wrapping_add(1);
        h1[i1] = h1[i1].wrapping_add(1);
        h2[i2] = h2[i2].wrapping_add(1);
        h3[i3] = h3[i3].wrapping_add(1);
        let i4 = chunk[4] as usize;
        let i5 = chunk[5] as usize;
        let i6 = chunk[6] as usize;
        let i7 = chunk[7] as usize;
        h0[i4] = h0[i4].wrapping_add(1);
        h1[i5] = h1[i5].wrapping_add(1);
        h2[i6] = h2[i6].wrapping_add(1);
        h3[i7] = h3[i7].wrapping_add(1);
    }
    for &sample in remainder {
        let idx = sample as usize;
        h0[idx] = h0[idx].wrapping_add(1);
    }
    let target = data.len().saturating_sub(1).saturating_mul(numerator) / denominator;
    let mut cumulative = 0usize;
    for level in 0..256 {
        cumulative +=
            h0[level] as usize + h1[level] as usize + h2[level] as usize + h3[level] as usize;
        if cumulative > target {
            return level as u8;
        }
    }
    255
}

/// Completes an accepted photo zone across a dark glossy continuation.
///
/// Glossy black relief can be too edge-dense for the normal seed cascade even
/// when it is the lower part of a photograph that already earned a zone. Only
/// compact dark masses that are physically close to an accepted zone are
/// eligible here; thin rules and text never acquire the minimum two-dimensional
/// span or density. Reconstruction still uses the existing Wolf substrate and
/// its physical halo, so the completion adds the subject's recoverable tone
/// rather than changing the calibrated region verdict.
fn complete_adjacent_dark_zones(
    gray: &GrayImage,
    accepted: &BinaryImage,
    binary: &BinaryImage,
    closed: &BinaryImage,
    dpi: f64,
) -> BinaryImage {
    if accepted.count_black() == 0 {
        return accepted.clone();
    }

    // The producer's coarse background averages a glossy black base into the
    // lower midtones, so its near-black evidence is just below this ceiling.
    // This is still below the paper core; density, span, grouping, and the
    // accepted-zone corridor jointly narrow the completion rule.
    let dark_ceiling = luminance_percentile(gray, 3, 4).saturating_sub(8);
    let recovery_radius = (dpi * 3.0 / 25.4).round().clamp(4.0, 64.0) as usize;
    let completion_context = dilate(accepted, recovery_radius, recovery_radius);
    let dark_candidates = BinaryImage::from_fn_parallel(gray.width(), gray.height(), |x, y| {
        gray.get(x, y) <= dark_ceiling && completion_context.get(x, y)
    });
    let density_radius = (dpi * 2.0 / 25.4).round().clamp(2.0, 16.0) as usize;
    let dense_dark = filter_dense_regions(&dark_candidates, density_radius, 1, 3);
    if dense_dark.count_black() == 0 {
        return accepted.clone();
    }

    let grouping_radius = (dpi * 1.0 / 25.4).round().clamp(1.0, 16.0) as usize;
    // Group the complete dark footprint, not only its dense interior. The
    // lower rim of a glossy foot is often a sparse near-black contour; the
    // dense field remains the compactness guard while the raw footprint gives
    // reconstruction the width profile that continues below the plate.
    let grouped =
        ComponentMap::from_binary(&dilate(&dark_candidates, grouping_radius, grouping_radius));
    let minimum_span = (dpi * 3.0 / 25.4).round().max(8.0) as usize;
    let adjacency_radius = (dpi * 1.5 / 25.4).round().clamp(2.0, 32.0) as usize;
    let accepted_halo = dilate(accepted, adjacency_radius, adjacency_radius);
    let component_count = grouped.components().len();
    let mut dark_counts = vec![0usize; component_count + 1];
    let mut dense_counts = vec![0usize; component_count + 1];
    let mut dark_bounds = vec![None::<(usize, usize, usize, usize)>; component_count + 1];
    let mut touches_accepted = vec![false; component_count + 1];
    let mut profile_min_width = vec![usize::MAX; component_count + 1];
    let mut profile_max_width = vec![0usize; component_count + 1];
    let mut row_left = vec![usize::MAX; component_count + 1];
    let mut row_right = vec![0usize; component_count + 1];
    let mut row_labels = Vec::new();
    for y in 0..gray.height() {
        for x in 0..gray.width() {
            if !dark_candidates.get(x, y) {
                continue;
            }
            let label = grouped.label_at(x, y) as usize;
            if label == 0 {
                continue;
            }
            dark_counts[label] += 1;
            dark_bounds[label] = Some(
                dark_bounds[label].map_or((x, y, x, y), |(left, top, right, bottom)| {
                    (left.min(x), top.min(y), right.max(x), bottom.max(y))
                }),
            );
            if dense_dark.get(x, y) {
                dense_counts[label] += 1;
            }
            if accepted_halo.get(x, y) {
                touches_accepted[label] = true;
            }
            if row_left[label] == usize::MAX {
                row_labels.push(label);
            }
            row_left[label] = row_left[label].min(x);
            row_right[label] = row_right[label].max(x);
        }
        for label in row_labels.drain(..) {
            let width = row_right[label] - row_left[label] + 1;
            profile_min_width[label] = profile_min_width[label].min(width);
            profile_max_width[label] = profile_max_width[label].max(width);
            row_left[label] = usize::MAX;
            row_right[label] = 0;
        }
    }

    let mut absorb = vec![false; component_count + 1];
    for component in grouped.components() {
        let label = component.label as usize;
        let Some((left, top, right, bottom)) = dark_bounds[label] else {
            continue;
        };
        let width = right - left + 1;
        let height = bottom - top + 1;
        let area = width.saturating_mul(height);
        // A component's grouped bbox includes the physical joining halo; use
        // the unexpanded dark bbox for compactness so a sparse line cannot
        // pass merely because its dilation is long.
        let compact = dense_counts[label].saturating_mul(10) >= area;
        // A dark rule can be both dense and adjacent to a photo. A real
        // three-dimensional foot changes width as it descends; requiring a
        // modest row-profile change keeps a constant-width rule out without
        // requiring texture or an absolute luminance value.
        let profile_varies = profile_min_width[label] != usize::MAX
            && profile_min_width[label].saturating_mul(5)
                <= profile_max_width[label].saturating_mul(4);
        if width >= minimum_span
            && height >= minimum_span
            && compact
            && profile_varies
            && touches_accepted[label]
        {
            absorb[label] = true;
        }
    }
    if !absorb.iter().any(|&value| value) {
        return accepted.clone();
    }

    let completion_seed = BinaryImage::from_fn_parallel(gray.width(), gray.height(), |x, y| {
        let label = grouped.label_at(x, y) as usize;
        label > 0 && absorb[label] && dark_candidates.get(x, y)
    });
    let recovery_zone = dilate(&completion_seed, recovery_radius, recovery_radius);
    let recovery_mask = binary.or(closed).or(&completion_seed).and(&recovery_zone);
    let recovered = fill_enclosed_holes(&reconstruct_binary(&completion_seed, &recovery_mask));
    accepted.or(&recovered)
}

#[cfg(test)]
pub(crate) fn derive_halftone_zones(gray: &GrayImage, dpi: f64) -> BinaryImage {
    derive_halftone_zones_with_wolf(gray, dpi, None)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `full_words * 32` must not exceed
/// `g_row.len()`, `max_row.len()`, `min_row.len()`, and `full_words <= out_row.len()`.
unsafe fn smooth_candidates_row_avx2(
    out_row: &mut [u32],
    g_row: &[u8],
    max_row: &[u8],
    min_row: &[u8],
    full_words: usize,
    smooth_ceiling: u8,
) {
    use core::arch::x86_64::{
        _mm256_and_si256, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm256_set1_epi8, _mm256_subs_epu8, _mm256_xor_si256,
    };
    let sign = _mm256_set1_epi8(0x80u8 as i8);
    let v_lo_s = _mm256_set1_epi8((8u8 ^ 0x80) as i8);
    let v_hi_s = _mm256_set1_epi8((smooth_ceiling ^ 0x80) as i8);
    let v_edge_s = _mm256_set1_epi8((48u8 ^ 0x80) as i8);
    let gp = g_row.as_ptr();
    let mxp = max_row.as_ptr();
    let mnp = min_row.as_ptr();
    for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
        let base = wi * 32;
        let g = _mm256_loadu_si256(gp.add(base).cast());
        let mx = _mm256_loadu_si256(mxp.add(base).cast());
        let mn = _mm256_loadu_si256(mnp.add(base).cast());
        let gs = _mm256_xor_si256(g, sign);
        let diff_s = _mm256_xor_si256(_mm256_subs_epu8(mx, mn), sign);
        let ok = _mm256_and_si256(
            _mm256_and_si256(_mm256_cmpgt_epi8(gs, v_lo_s), _mm256_cmpgt_epi8(v_hi_s, gs)),
            _mm256_cmpgt_epi8(v_edge_s, diff_s),
        );
        *target = (_mm256_movemask_epi8(ok) as u32).reverse_bits();
    }
}

pub(crate) fn derive_halftone_zones_with_wolf(
    gray: &GrayImage,
    dpi: f64,
    precomputed_wolf: Option<&BinaryImage>,
) -> BinaryImage {
    if gray.width() == 0 || gray.height() == 0 {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let owned_binary;
    let binary = match precomputed_wolf {
        Some(wolf) => wolf,
        None => {
            owned_binary = threshold_local(
                gray,
                25,
                LocalThreshold::Wolf {
                    k: 0.5,
                    deviation_floor: 3.0,
                    minimum_percentile: 0.01,
                    hard_ink: 48,
                    hard_paper: 248,
                },
            );
            &owned_binary
        }
    };
    let reduced = reduce_rank4(&reduce_rank4(binary));
    let mass_seed = expand_replicate(&open(&reduced, 2, 2), gray.width(), gray.height(), 4);
    // A photograph at analysis scale offers one of two signals: dense dark
    // MASS (shadows, printed halftone) that survives the rank cascade, or
    // smooth MID-GRAY fields (skin, stone, sky) that binarize to nothing.
    // Text and line art offer neither — type is paper-and-ink, hatching is
    // edge, not field. Seed from both signals; the verdict below rejects
    // whatever line art sneaks through on mass alone. Bold type survives
    // the cascade only as isolated pellets, which the smoothness-free
    // 2 mm density test cannot turn into fields, and whose tight tonal
    // concentration the spread verdict rejects.
    // Both radii are physical, not pixel, quantities. The classifier runs on
    // the bounded analysis raster (currently at most 150 dpi), so the clamps
    // keep the calibrated 1 px blur / 3 px texture windows stable at that
    // ceiling and on lower-DPI inputs. The final render is not a second
    // halftone-classification scale.
    let texture_radius = (dpi * 0.45 / 25.4).round().clamp(1.0, 8.0) as usize;
    let blur_radius = (dpi * 0.12 / 25.4).round().clamp(1.0, 4.0) as usize;
    // Edge statistics run on a lightly blurred plane: halftone dots are
    // finer than pen strokes, so a one-stroke-width mean filter collapses a
    // printed photograph's dot micro-contrast while hatching and engraved
    // lines keep theirs.
    let blurred = box_mean_gray(gray, blur_radius);
    let local_max = erode_gray(&blurred, texture_radius, texture_radius);
    let local_min = dilate_gray(&blurred, texture_radius, texture_radius);
    let paper_reference = luminance_percentile(gray, 3, 4);
    // The ceiling sits at genuine-tone depth: verso show-through is
    // attenuated by the paper and stays within ~45 of the paper shade, so
    // it must never seed a smooth field, or its page-wide tiles chain
    // every cluster together.
    let smooth_ceiling = paper_reference.saturating_sub(45);
    // Depth below the show-through ceiling is itself the seed evidence; a
    // flatness test here would reject the very fields this seed exists for.
    // A photographic reproduction of a textured subject (stone, fabric,
    // relief) is mottled at stroke scale — never locally flat — while its
    // tone runs deeper than paper attenuation physically allows verso bleed
    // to reach. Type is also deep but never 1/3-dense over a 2 mm disc, and
    // whatever bold blocks pass the density test concentrate at the ink
    // core, which the spread verdict rejects.
    // Strong-edge pixels are excluded with the same threshold the edge
    // verdict uses: a glyph at analysis scale is nothing but strong edges,
    // and admitting glyph ink as depth evidence lets a photo's cluster
    // reconstruct across its caption into the text column, where typeset
    // labels then misclassify the merged region as a map. Photo mottle
    // stays below this gradient almost everywhere, so photos keep seeding.
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    let smooth_candidates =
        BinaryImage::from_row_words(gray.width(), gray.height(), |y, out_row| {
            let g_row = gray.row(y);
            let max_row = local_max.row(y);
            let min_row = local_min.row(y);
            let width = g_row.len();
            let full_words = width / 32;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{
                    i8x16_bitmask, u8x16_gt, u8x16_lt, u8x16_splat, u8x16_sub_sat, v128, v128_and,
                    v128_load,
                };
                let v_lo = u8x16_splat(8);
                let v_hi = u8x16_splat(smooth_ceiling);
                let v_edge = u8x16_splat(48);
                let gp = g_row.as_ptr();
                let mxp = max_row.as_ptr();
                let mnp = min_row.as_ptr();
                for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
                    let base = wi * 32;
                    let (m0, m1) = unsafe {
                        let g0 = v128_load(gp.add(base).cast::<v128>());
                        let g1 = v128_load(gp.add(base + 16).cast::<v128>());
                        let mx0 = v128_load(mxp.add(base).cast::<v128>());
                        let mx1 = v128_load(mxp.add(base + 16).cast::<v128>());
                        let mn0 = v128_load(mnp.add(base).cast::<v128>());
                        let mn1 = v128_load(mnp.add(base + 16).cast::<v128>());
                        let ok0 = v128_and(
                            v128_and(u8x16_gt(g0, v_lo), u8x16_lt(g0, v_hi)),
                            u8x16_lt(u8x16_sub_sat(mx0, mn0), v_edge),
                        );
                        let ok1 = v128_and(
                            v128_and(u8x16_gt(g1, v_lo), u8x16_lt(g1, v_hi)),
                            u8x16_lt(u8x16_sub_sat(mx1, mn1), v_edge),
                        );
                        (i8x16_bitmask(ok0), i8x16_bitmask(ok1))
                    };
                    *target = (u32::from(m0.reverse_bits()) << 16) | u32::from(m1.reverse_bits());
                }
            }
            #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
            {
                use core::arch::aarch64::{
                    vandq_u8, vcgtq_u8, vcltq_u8, vdupq_n_u8, vgetq_lane_u32, vld1q_u8, vpaddq_u8,
                    vqsubq_u8, vreinterpretq_u32_u8,
                };
                const BIT_WEIGHTS: [u8; 16] =
                    [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
                let gp = g_row.as_ptr();
                let mxp = max_row.as_ptr();
                let mnp = min_row.as_ptr();
                // SAFETY: `full_words * 32 <= width == g_row.len() == max_row.len() == min_row.len()`.
                unsafe {
                    let v_lo = vdupq_n_u8(8);
                    let v_hi = vdupq_n_u8(smooth_ceiling);
                    let v_edge = vdupq_n_u8(48);
                    let weights = vld1q_u8(BIT_WEIGHTS.as_ptr());
                    for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
                        let base = wi * 32;
                        let g0 = vld1q_u8(gp.add(base));
                        let g1 = vld1q_u8(gp.add(base + 16));
                        let mx0 = vld1q_u8(mxp.add(base));
                        let mx1 = vld1q_u8(mxp.add(base + 16));
                        let mn0 = vld1q_u8(mnp.add(base));
                        let mn1 = vld1q_u8(mnp.add(base + 16));
                        let ok0 = vandq_u8(
                            vandq_u8(vcgtq_u8(g0, v_lo), vcltq_u8(g0, v_hi)),
                            vcltq_u8(vqsubq_u8(mx0, mn0), v_edge),
                        );
                        let ok1 = vandq_u8(
                            vandq_u8(vcgtq_u8(g1, v_lo), vcltq_u8(g1, v_hi)),
                            vcltq_u8(vqsubq_u8(mx1, mn1), v_edge),
                        );
                        let p1 = vpaddq_u8(vandq_u8(ok0, weights), vandq_u8(ok1, weights));
                        let p2 = vpaddq_u8(p1, p1);
                        let p3 = vpaddq_u8(p2, p2);
                        *target = u32::from_be(vgetq_lane_u32::<0>(vreinterpretq_u32_u8(p3)));
                    }
                }
            }
            #[cfg(not(any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                all(target_arch = "aarch64", target_feature = "neon")
            )))]
            {
                let scalar_row = |out_row: &mut [u32]| {
                    for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
                        let base = wi * 32;
                        let mut word = 0u32;
                        for bit in 0..32 {
                            let x = base + bit;
                            let value = g_row[x];
                            let ok = value > 8
                                && value < smooth_ceiling
                                && max_row[x].saturating_sub(min_row[x]) < 48;
                            word |= u32::from(ok) << (31 - bit);
                        }
                        *target = word;
                    }
                };
                #[cfg(target_arch = "x86_64")]
                if has_avx2 {
                    // SAFETY: `has_avx2` verified AVX2 support and `full_words * 32 <= width`.
                    unsafe {
                        smooth_candidates_row_avx2(
                            out_row,
                            g_row,
                            max_row,
                            min_row,
                            full_words,
                            smooth_ceiling,
                        );
                    }
                } else {
                    scalar_row(out_row);
                }
                #[cfg(not(target_arch = "x86_64"))]
                scalar_row(out_row);
            }
            let rem_base = full_words * 32;
            if rem_base < width {
                let mut word = 0u32;
                for bit in 0..(width - rem_base) {
                    let x = rem_base + bit;
                    let value = g_row[x];
                    let ok = value > 8
                        && value < smooth_ceiling
                        && max_row[x].saturating_sub(min_row[x]) < 48;
                    word |= u32::from(ok) << (31 - bit);
                }
                out_row[full_words] = word;
            }
        });
    let density_radius = (dpi * 2.0 / 25.4).round().clamp(2.0, 16.0) as usize;
    let seed = if smooth_candidates.count_black() == 0 {
        mass_seed
    } else {
        let smooth_seed = filter_dense_regions(&smooth_candidates, density_radius, 1, 3);
        mass_seed.or(&smooth_seed)
    };
    if seed.count_black() == 0 {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let growth_radius = (dpi * 3.0 / 25.4).round().clamp(4.0, 64.0) as usize;
    let cluster_radius = (dpi * 2.0 / 25.4).round().clamp(2.0, 24.0) as usize;
    let closed = close(binary, 4, 4);
    let clusters = ComponentMap::from_binary(&dilate(&seed, cluster_radius, cluster_radius));
    let cluster_count = clusters.components().len();
    let minimum_span = (dpi * 12.0 / 25.4).round().max(8.0) as usize;
    let mut candidates = BinaryImage::new(gray.width(), gray.height());
    for cluster_index in 0..cluster_count {
        let cluster = &clusters.components()[cluster_index];
        let span_x = cluster.right - cluster.left + 1;
        let span_y = cluster.bottom - cluster.top + 1;
        if span_x < minimum_span || span_y < minimum_span {
            continue;
        }
        let Some((left, top, region)) =
            reconstruct_cluster_region(&seed, &closed, &clusters, cluster, growth_radius)
        else {
            continue;
        };
        for y in 0..region.height() {
            for x in 0..region.width() {
                if region.get(x, y) {
                    candidates.set(left + x, top + y, true);
                }
            }
        }
    }
    if candidates.count_black() == 0 {
        return candidates;
    }
    let sized = ComponentMap::from_binary(&candidates).retain(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        width >= minimum_span && height >= minimum_span
    });
    if sized.count_black() == 0 {
        return sized;
    }
    let candidates = fill_enclosed_holes(&sized);
    // Two verdicts separate photographs from line art that also carries
    // mass or smooth fields. SPREAD: a photograph's tones scatter away
    // from both the ink core and the paper core; line art concentrates at
    // both. EDGE DENSITY: hatching, engraving and type are made of strokes
    // — a large share of their pixels sit on strong local gradients —
    // while photographic fields are smooth almost everywhere.
    let paper_core_floor = paper_reference.saturating_sub(20);
    let lgm_mask = crate::tonal_evidence::low_gradient_midtone_mask(gray);
    let regions = ComponentMap::from_binary(&candidates);
    let mut histograms = vec![[0usize; 256]; regions.components().len() + 1];
    let mut edge_counts = vec![0usize; regions.components().len() + 1];
    let mut lgm_counts = vec![0usize; regions.components().len() + 1];
    regions.for_each_run(|y, start, end, label_u32| {
        let label = label_u32 as usize;
        let g_row = gray.row(y);
        let max_row = local_max.row(y);
        let min_row = local_min.row(y);
        let lgm_words = lgm_mask.row_words(y);
        let hist = &mut histograms[label];
        let mut edges = 0usize;
        let mut lgm = 0usize;
        for x in start..end {
            hist[usize::from(g_row[x])] += 1;
            edges += usize::from(max_row[x].saturating_sub(min_row[x]) >= 48);
            lgm += ((lgm_words[x >> 5] >> (31 - (x & 31))) & 1) as usize;
        }
        edge_counts[label] += edges;
        lgm_counts[label] += lgm;
    });
    let accepted = regions.retain(|component| {
        let histogram = &histograms[component.label as usize];
        let total: usize = histogram.iter().sum();
        if total == 0 {
            return false;
        }
        let mut cumulative = 0usize;
        let ink_reference = histogram
            .iter()
            .position(|&count| {
                cumulative += count;
                cumulative * 10 > total
            })
            .unwrap_or(0) as u8;
        let ink_core_ceiling = ink_reference.saturating_add(20);
        let spread: usize = histogram
            .iter()
            .enumerate()
            .filter(|&(value, _)| {
                value > usize::from(ink_core_ceiling) && value < usize::from(paper_core_floor)
            })
            .map(|(_, &count)| count)
            .sum();
        let spread_fraction = spread as f64 / total as f64;
        let edge_fraction = edge_counts[component.label as usize] as f64 / total as f64;
        let lgm_fraction = lgm_counts[component.label as usize] as f64 / total as f64;
        // Two-tier verdict: strong tonal spread tolerates stroke texture
        // (busy halftone prints), while marginal spread must be smooth —
        // that is what separates a dark relief photograph from a line
        // diagram whose spread is identical. Manuscript plates and palimpsests
        // carry dense strokes over continuous parchment tone, so high edge
        // density is also tolerated when low-gradient interior midtones are
        // substantially present inside the component (pure line art/hatching
        // has near-zero interior low-gradient midtones).
        if spread_fraction >= 0.30 {
            edge_fraction < 0.55
                || (edge_fraction < 0.80
                    && lgm_fraction
                        >= crate::tonal_evidence::COMPONENT_MIN_LOW_GRADIENT_MIDTONE_FRACTION)
        } else {
            spread_fraction >= 0.18 && edge_fraction < 0.30
        }
    });
    complete_adjacent_dark_zones(gray, &accepted, binary, &closed, dpi)
}

pub(crate) fn box_mean_gray(image: &GrayImage, radius: usize) -> GrayImage {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 || radius == 0 {
        return image.clone();
    }
    // Zero-allocation sliding 3x3 fast path for the common `radius == 1` blur
    // (100% of 150 DPI analysis calls). Exact reciprocal multiply `(sum * 7282) >> 16`
    // is bit-identical to `sum / 9` for all `sum in 0..=2295`.
    if radius == 1 && width >= 3 && height >= 3 {
        let mut output = GrayImage::new(width, height, 0);
        let out_data = output.data_mut();
        // Top row (y = 0, 2 rows high: y = 0..=1)
        {
            let r0 = image.row(0);
            let r1 = image.row(1);
            let dst = &mut out_data[0..width];
            let mut c_prev = u32::from(r0[0]).wrapping_add(u32::from(r1[0]));
            let mut c_curr = u32::from(r0[1]).wrapping_add(u32::from(r1[1]));
            dst[0] = (c_prev.wrapping_add(c_curr) >> 2) as u8;
            for x in 1..width - 1 {
                let c_next = u32::from(r0[x + 1]).wrapping_add(u32::from(r1[x + 1]));
                let sum = c_prev.wrapping_add(c_curr).wrapping_add(c_next);
                // Exact `sum / 6` for `sum in 0..=1530`: `(sum * 10923) >> 16`.
                dst[x] = ((sum.wrapping_mul(10923)) >> 16) as u8;
                c_prev = c_curr;
                c_curr = c_next;
            }
            dst[width - 1] = (c_prev.wrapping_add(c_curr) >> 2) as u8;
        }
        // Interior rows (y = 1..height-1, 3 rows high)
        for y in 1..height - 1 {
            let r0 = image.row(y - 1);
            let r1 = image.row(y);
            let r2 = image.row(y + 1);
            let dst = &mut out_data[y * width..(y + 1) * width];
            let mut c_prev = u32::from(r0[0])
                .wrapping_add(u32::from(r1[0]))
                .wrapping_add(u32::from(r2[0]));
            let mut c_curr = u32::from(r0[1])
                .wrapping_add(u32::from(r1[1]))
                .wrapping_add(u32::from(r2[1]));
            dst[0] = ((c_prev.wrapping_add(c_curr).wrapping_mul(10923)) >> 16) as u8;
            for x in 1..width - 1 {
                let c_next = u32::from(r0[x + 1])
                    .wrapping_add(u32::from(r1[x + 1]))
                    .wrapping_add(u32::from(r2[x + 1]));
                let sum = c_prev.wrapping_add(c_curr).wrapping_add(c_next);
                dst[x] = ((sum.wrapping_mul(7282)) >> 16) as u8;
                c_prev = c_curr;
                c_curr = c_next;
            }
            dst[width - 1] = ((c_prev.wrapping_add(c_curr).wrapping_mul(10923)) >> 16) as u8;
        }
        // Bottom row (y = height - 1, 2 rows high: height-2..=height-1)
        {
            let r0 = image.row(height - 2);
            let r1 = image.row(height - 1);
            let dst = &mut out_data[(height - 1) * width..height * width];
            let mut c_prev = u32::from(r0[0]).wrapping_add(u32::from(r1[0]));
            let mut c_curr = u32::from(r0[1]).wrapping_add(u32::from(r1[1]));
            dst[0] = (c_prev.wrapping_add(c_curr) >> 2) as u8;
            for x in 1..width - 1 {
                let c_next = u32::from(r0[x + 1]).wrapping_add(u32::from(r1[x + 1]));
                let sum = c_prev.wrapping_add(c_curr).wrapping_add(c_next);
                dst[x] = ((sum.wrapping_mul(10923)) >> 16) as u8;
                c_prev = c_curr;
                c_curr = c_next;
            }
            dst[width - 1] = (c_prev.wrapping_add(c_curr) >> 2) as u8;
        }
        return output;
    }
    let stride = width + 1;
    let mut integral = vec![0u64; stride * (height + 1)];
    for y in 0..height {
        let src_row = image.row(y);
        let mut row_sum = 0u64;
        let prev_off = y * stride;
        let curr_off = (y + 1) * stride;
        for (x, &px) in src_row.iter().enumerate() {
            row_sum = row_sum.wrapping_add(u64::from(px));
            integral[curr_off + x + 1] = integral[prev_off + x + 1].wrapping_add(row_sum);
        }
    }
    let mut output = GrayImage::new(width, height, 0);
    let out_data = output.data_mut();
    for y in 0..height {
        let top = y.saturating_sub(radius);
        let bottom = (y + radius + 1).min(height);
        let top_off = top * stride;
        let bot_off = bottom * stride;
        let dy = (bottom - top) as u64;
        let dst = &mut out_data[y * width..(y + 1) * width];
        for (x, out_px) in dst.iter_mut().enumerate() {
            let left = x.saturating_sub(radius);
            let right = (x + radius + 1).min(width);
            let sum = integral[bot_off + right]
                .wrapping_add(integral[top_off + left])
                .wrapping_sub(integral[top_off + right])
                .wrapping_sub(integral[bot_off + left]);
            let window = ((right - left) as u64) * dy;
            *out_px = (sum / window.max(1)) as u8;
        }
    }
    output
}

/// Reconstruct one seed component inside the only area where its growth can
/// reach. `clusters` is the component map of a dilated seed, so every seed
/// pixel carrying `cluster.label` lies inside the component bounds. Expanding
/// those bounds by the growth radius is therefore sufficient to reproduce the
/// full-page dilation and reconstruction, including clipping at page edges.
fn reconstruct_cluster_region(
    seed: &BinaryImage,
    closed: &BinaryImage,
    clusters: &ComponentMap,
    cluster: &Component,
    growth_radius: usize,
) -> Option<(usize, usize, BinaryImage)> {
    let left = cluster.left.saturating_sub(growth_radius);
    let top = cluster.top.saturating_sub(growth_radius);
    let right = cluster
        .right
        .saturating_add(growth_radius)
        .saturating_add(1)
        .min(seed.width());
    let bottom = cluster
        .bottom
        .saturating_add(growth_radius)
        .saturating_add(1)
        .min(seed.height());
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    if width == 0 || height == 0 {
        return None;
    }

    let cluster_seed = BinaryImage::from_fn_parallel(width, height, |x, y| {
        let source_x = left + x;
        let source_y = top + y;
        seed.get(source_x, source_y) && clusters.label_at(source_x, source_y) == cluster.label
    });
    let growth_zone = dilate(&cluster_seed, growth_radius, growth_radius);
    // Seed pixels are direct tone evidence and belong in the recovery
    // substrate: a low-contrast photograph barely registers under Wolf, so
    // reconstructing only through the binarized plane would shrink its region
    // to the few strokes Wolf happened to mark.
    let clipped_mask = BinaryImage::from_fn_parallel(width, height, |x, y| {
        let source_x = left + x;
        let source_y = top + y;
        (closed.get(source_x, source_y) || seed.get(source_x, source_y)) && growth_zone.get(x, y)
    });
    Some((left, top, reconstruct_binary(&cluster_seed, &clipped_mask)))
}

/// Keeps mask pixels whose 2-D neighborhood is at least a third occupied by
/// the mask; isolated marks and thin strokes fall below the ratio.
fn filter_dense_regions(
    mask: &BinaryImage,
    radius: usize,
    numerator: u64,
    denominator: u64,
) -> BinaryImage {
    let width = mask.width();
    let height = mask.height();
    if width == 0 || height == 0 {
        return mask.clone();
    }
    let stride = width + 1;
    let mut integral = vec![0u32; stride * (height + 1)];
    for y in 0..height {
        let mask_words = mask.row_words(y);
        let (prev_part, next_part) = integral.split_at_mut((y + 1) * stride);
        let prev_row = &prev_part[y * stride..(y + 1) * stride];
        let curr_row = &mut next_part[..stride];
        let mut row_sum = 0u32;
        let full_words = width / 32;
        for (wi, &w) in mask_words.iter().enumerate().take(full_words) {
            let base = wi * 32;
            if w == 0 {
                for bit in 0..32 {
                    let x = base + bit;
                    curr_row[x + 1] = prev_row[x + 1] + row_sum;
                }
            } else {
                for bit in 0..32 {
                    let x = base + bit;
                    row_sum += (w >> (31 - bit)) & 1;
                    curr_row[x + 1] = prev_row[x + 1] + row_sum;
                }
            }
        }
        let rem_base = full_words * 32;
        if rem_base < width {
            let w = mask_words[full_words];
            for bit in 0..(width - rem_base) {
                let x = rem_base + bit;
                row_sum += (w >> (31 - bit)) & 1;
                curr_row[x + 1] = prev_row[x + 1] + row_sum;
            }
        }
    }
    BinaryImage::from_row_words(width, height, |y, out_row| {
        let mask_words = mask.row_words(y);
        let top = y.saturating_sub(radius);
        let bottom = (y + radius + 1).min(height);
        let row_h = (bottom - top) as u64;
        let top_row = &integral[top * stride..(top + 1) * stride];
        let bot_row = &integral[bottom * stride..(bottom + 1) * stride];
        for (wi, (&mw, target)) in mask_words.iter().zip(out_row.iter_mut()).enumerate() {
            if mw == 0 {
                *target = 0;
                continue;
            }
            let base = wi * 32;
            let mut bits = mw;
            let mut kept = 0u32;
            while bits != 0 {
                let bit = bits.leading_zeros() as usize;
                let bit_mask = 1u32 << (31 - bit);
                bits &= !bit_mask;
                let x = base + bit;
                let left = x.saturating_sub(radius);
                let right = (x + radius + 1).min(width);
                let count =
                    u64::from(bot_row[right] + top_row[left] - top_row[right] - bot_row[left]);
                let window = ((right - left) as u64) * row_h;
                if count.saturating_mul(denominator) >= window.saturating_mul(numerator) {
                    kept |= bit_mask;
                }
            }
            *target = kept;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_dark_mass_adjacent_to_a_photo_zone_is_completed() {
        let mut gray = GrayImage::new(240, 240, 255);
        let mut accepted = BinaryImage::new(240, 240);
        let mut binary = BinaryImage::new(240, 240);
        for y in 32..112 {
            for x in 64..176 {
                accepted.set(x, y, true);
            }
        }
        for y in 112..130 {
            let inset = (y - 112).min(8);
            for x in 80 + inset..160 - inset {
                gray.set(x, y, 16 + ((x + y) % 20) as u8);
                binary.set(x, y, true);
            }
        }
        let completed = complete_adjacent_dark_zones(&gray, &accepted, &binary, &binary, 150.0);
        assert!(completed.get(120, 120));
        assert!(!completed.get(120, 144));
        assert!(!completed.get(32, 144));
    }

    #[test]
    fn thin_dark_rule_adjacent_to_a_photo_zone_is_not_completed() {
        let mut gray = GrayImage::new(240, 240, 255);
        let mut accepted = BinaryImage::new(240, 240);
        let mut binary = BinaryImage::new(240, 240);
        for y in 32..112 {
            for x in 64..176 {
                accepted.set(x, y, true);
            }
        }
        for x in 64..176 {
            gray.set(x, 112, 16);
            binary.set(x, 112, true);
        }
        let completed = complete_adjacent_dark_zones(&gray, &accepted, &binary, &binary, 150.0);
        assert_eq!(completed, accepted);
    }

    #[test]
    fn constant_width_dark_rule_adjacent_to_a_photo_is_not_completed() {
        let mut gray = GrayImage::new(240, 240, 255);
        let mut accepted = BinaryImage::new(240, 240);
        let mut binary = BinaryImage::new(240, 240);
        for y in 32..112 {
            for x in 64..176 {
                accepted.set(x, y, true);
            }
        }
        for y in 112..132 {
            for x in 64..176 {
                gray.set(x, y, 16);
                binary.set(x, y, true);
            }
        }
        let completed = complete_adjacent_dark_zones(&gray, &accepted, &binary, &binary, 150.0);
        assert_eq!(completed, accepted);
    }

    #[test]
    fn dense_random_photo_texture_survives_as_a_zone() {
        // A photograph at analysis scale: contiguous shadow masses beside
        // midtone fields, not a uniform ink slab and not per-pixel noise.
        let mut image = GrayImage::new(320, 320, 255);
        for y in 48..272 {
            for x in 48..272 {
                let cell = (x / 24 + y / 24) % 2 == 0;
                let value = if cell {
                    30 + ((x * 37 + y * 61) % 24) as u8
                } else {
                    120 + ((x * 13 + y * 41) % 48) as u8
                };
                image.set(x, y, value);
            }
        }
        let zones = derive_halftone_zones(&image, 150.0);
        assert!(zones.get(160, 160));
        assert!(!zones.get(20, 20));
    }

    #[test]
    fn one_pixel_hatching_does_not_seed_a_zone() {
        let mut image = GrayImage::new(320, 320, 255);
        for y in (48..272).step_by(4) {
            for x in 48..272 {
                image.set(x, y, 20);
            }
        }
        for x in (48..272).step_by(4) {
            for y in 48..272 {
                image.set(x, y, 20);
            }
        }
        assert_eq!(derive_halftone_zones(&image, 150.0).count_black(), 0);
    }

    #[test]
    fn text_lines_do_not_seed_a_zone() {
        let mut image = GrayImage::new(320, 320, 255);
        for y in (48..272).step_by(9) {
            for x in 48..272 {
                image.set(x, y, 20);
            }
        }
        assert_eq!(derive_halftone_zones(&image, 150.0).count_black(), 0);
    }

    #[test]
    fn hole_fill_keeps_a_bright_photo_interior() {
        let mut image = GrayImage::new(320, 320, 255);
        for y in 48..272 {
            for x in 48..272 {
                if !(112..208).contains(&x) || !(112..208).contains(&y) {
                    let cell = (x / 24 + y / 24) % 2 == 0;
                    let value = if cell {
                        30 + ((x * 37 + y * 61) % 24) as u8
                    } else {
                        120 + ((x * 13 + y * 41) % 48) as u8
                    };
                    image.set(x, y, value);
                }
            }
        }
        let zones = derive_halftone_zones(&image, 150.0);
        assert!(zones.get(160, 160));
        assert!(!zones.get(20, 20));
    }

    #[test]
    fn cluster_local_reconstruction_matches_full_page_reference_at_edges() {
        let width = 96;
        let height = 72;
        let growth_radius = 7;
        let cluster_radius = 2;
        let mut seed = BinaryImage::new(width, height);
        for y in 2..14 {
            for x in 3..18 {
                seed.set(x, y, (x + y) % 4 != 0);
            }
        }
        for y in 50..66 {
            for x in 76..94 {
                seed.set(x, y, (x * 3 + y) % 5 != 0);
            }
        }
        let clusters = ComponentMap::from_binary(&dilate(&seed, cluster_radius, cluster_radius));
        let mut closed = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let near_first = x < 26 && y < 22;
                let near_second = x > 68 && y > 42;
                closed.set(x, y, near_first || near_second || (x + y) % 29 == 0);
            }
        }

        let mut expected = BinaryImage::new(width, height);
        let mut actual = BinaryImage::new(width, height);
        for cluster in clusters.components() {
            let label = cluster.label;
            let full_seed = BinaryImage::from_fn_parallel(width, height, |x, y| {
                seed.get(x, y) && clusters.label_at(x, y) == label
            });
            let full_growth = dilate(&full_seed, growth_radius, growth_radius);
            let full_mask = BinaryImage::from_fn_parallel(width, height, |x, y| {
                (closed.get(x, y) || seed.get(x, y)) && full_growth.get(x, y)
            });
            let full_region = reconstruct_binary(&full_seed, &full_mask);
            expected = expected.or(&full_region);

            let Some((left, top, local_region)) =
                reconstruct_cluster_region(&seed, &closed, &clusters, cluster, growth_radius)
            else {
                panic!("non-empty cluster produced no local region");
            };
            for y in 0..local_region.height() {
                for x in 0..local_region.width() {
                    if local_region.get(x, y) {
                        actual.set(left + x, top + y, true);
                    }
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn box_mean_gray_writes_a_tight_visible_output_for_padded_input() {
        let width = 9;
        let height = 7;
        let mut image = GrayImage::with_stride(width, height, width + 5, 3);
        for y in 0..height {
            for x in 0..width {
                image.set(x, y, (x * 11 + y * 17) as u8);
            }
        }
        let output = box_mean_gray(&image, 1);
        assert_eq!(output.stride(), width);
        for y in 0..height {
            for x in 0..width {
                let left = x.saturating_sub(1);
                let top = y.saturating_sub(1);
                let right = (x + 2).min(width);
                let bottom = (y + 2).min(height);
                let mut sum = 0u64;
                for sample_y in top..bottom {
                    for sample_x in left..right {
                        sum += u64::from(image.get(sample_x, sample_y));
                    }
                }
                let count = ((right - left) * (bottom - top)) as u64;
                assert_eq!(output.get(x, y), (sum / count) as u8);
            }
        }
    }
}
