use crate::parallel::prelude::*;
use std::borrow::Cow;

/// Owned tightly packed 8-bit RGB image.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RgbImage {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl RgbImage {
    pub fn new(width: usize, height: usize, fill: [u8; 3]) -> Self {
        let len = width.saturating_mul(height).saturating_mul(3);
        let data = if fill[0] == fill[1] && fill[1] == fill[2] {
            vec![fill[0]; len]
        } else {
            let mut data = vec![0; len];
            for pixel in data.chunks_exact_mut(3) {
                pixel.copy_from_slice(&fill);
            }
            data
        };
        Self {
            width,
            height,
            data,
        }
    }

    pub fn from_vec(width: usize, height: usize, data: Vec<u8>) -> Option<Self> {
        (data.len() == width.checked_mul(height)?.checked_mul(3)?).then_some(Self {
            width,
            height,
            data,
        })
    }

    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u8] {
        &self.data[y * self.width * 3..(y + 1) * self.width * 3]
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> [u8; 3] {
        let base = (y * self.width + x) * 3;
        [self.data[base], self.data[base + 1], self.data[base + 2]]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, value: [u8; 3]) {
        let base = (y * self.width + x) * 3;
        self.data[base] = value[0];
        self.data[base + 1] = value[1];
        self.data[base + 2] = value[2];
    }

    /// Resamples to the exact requested dimensions: area averaging where the
    /// image shrinks, bilinear interpolation where it grows.
    pub fn resample_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        assert!(out_width > 0);
        assert!(out_height > 0);
        if self.width == out_width && self.height == out_height {
            return self.clone();
        }
        if out_width <= self.width && out_height <= self.height {
            return self.area_average_to_dimensions(out_width, out_height);
        }
        self.interpolate(out_width, out_height, (0, 0), (out_width, out_height))
    }

    /// The `width` by `height` rectangle at (`x`, `y`) of
    /// `resample_to_dimensions(out_width, out_height)`, byte for byte. Where
    /// the image grows, only that rectangle is allocated and sampled.
    pub fn resample_region(
        &self,
        (out_width, out_height): (usize, usize),
        (x, y): (usize, usize),
        (width, height): (usize, usize),
    ) -> Self {
        assert!(width > 0 && x + width <= out_width);
        assert!(height > 0 && y + height <= out_height);
        let shrinks = out_width <= self.width && out_height <= self.height;
        if !shrinks {
            return self.interpolate(out_width, out_height, (x, y), (width, height));
        }
        let full = self.resample_to_dimensions(out_width, out_height);
        let mut data = Vec::with_capacity(width * height * 3);
        for row in y..y + height {
            data.extend_from_slice(&full.row(row)[x * 3..(x + width) * 3]);
        }
        Self {
            width,
            height,
            data,
        }
    }

    fn interpolate(
        &self,
        out_width: usize,
        out_height: usize,
        (left, top): (usize, usize),
        (width, height): (usize, usize),
    ) -> Self {
        let intermediate = if out_width < self.width {
            Cow::Owned(self.area_average_to_dimensions(out_width, self.height))
        } else if out_height < self.height {
            Cow::Owned(self.area_average_to_dimensions(self.width, out_height))
        } else {
            Cow::Borrowed(self)
        };
        let axis = |source, out, first: usize, len| {
            let samples = crate::gray::axis_samples(source, out).into_iter();
            samples.skip(first).take(len).collect::<Vec<_>>()
        };
        let x_samples = axis(intermediate.width, out_width, left, width);
        let y_samples = axis(intermediate.height, out_height, top, height);
        intermediate.sample(&x_samples, &y_samples)
    }

    /// The `width` by `height` rectangle at (`x`, `y`) of an image of `source`
    /// size enlarged to `out`, byte for byte as `resample_region` gives it.
    /// `read` is asked for the only part of the image it needs: x, y, width
    /// and height.
    pub fn enlarge_window<E>(
        source: (usize, usize),
        out: (usize, usize),
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        read: impl FnOnce(usize, usize, usize, usize) -> Result<Self, E>,
    ) -> Result<Self, E> {
        assert!(out.0 >= source.0 && out.1 >= source.1);
        let axis = |source, out, first: usize, len| {
            let samples = crate::gray::axis_samples(source, out).into_iter();
            let mut samples: Vec<_> = samples.skip(first).take(len).collect();
            let origin = samples[0].0;
            for (low, high, _) in &mut samples {
                (*low, *high) = (*low - origin, *high - origin);
            }
            let len = samples[samples.len() - 1].1 + 1;
            (samples, origin, len)
        };
        let (x_samples, x0, w) = axis(source.0, out.0, x, width);
        let (y_samples, y0, h) = axis(source.1, out.1, y, height);
        let window = read(x0, y0, w, h)?;
        assert_eq!((window.width, window.height), (w, h));
        Ok(window.sample(&x_samples, &y_samples))
    }

    /// Interpolates between two columns and two rows for every output pixel.
    fn sample(&self, x_samples: &[(usize, usize, f64)], y_map: &[(usize, usize, f64)]) -> Self {
        let (width, height) = (x_samples.len(), y_map.len());
        let x_map: Vec<(usize, usize, f64, f64)> = x_samples
            .iter()
            .map(|&(x0, x1, wx)| (x0.wrapping_mul(3), x1.wrapping_mul(3), 1.0 - wx, wx))
            .collect();
        let in_row_bytes = self.width.wrapping_mul(3);
        let mut output = Self::new(width, height, [0; 3]);
        output
            .data_mut()
            .par_chunks_mut(width * 3)
            .enumerate()
            .for_each(|(output_y, row)| {
                let (y0, y1, wy) = y_map[output_y];
                let wy0 = 1.0 - wy;
                let top_row = self.row(y0);
                let bottom_row = self.row(y1);
                assert!(top_row.len() >= in_row_bytes && bottom_row.len() >= in_row_bytes);
                let tp = top_row.as_ptr();
                let bp = bottom_row.as_ptr();

                #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                let mut ox = {
                    // SAFETY: `axis_samples` returns indices `< self.width`, so
                    // `b0 + 2 < in_row_bytes <= top_row.len(), bottom_row.len()`.
                    unsafe { bilinear_rgb_row_neon(tp, bp, row, &x_map, in_row_bytes, wy0, wy) }
                };
                #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                let mut ox = 0usize;

                while ox < width {
                    let (b0, b1, wx0, wx) = x_map[ox];
                    debug_assert!(b0 + 2 < in_row_bytes && b1 + 2 < in_row_bytes);
                    // SAFETY: `axis_samples` returns indices `< self.width`, so
                    // `b0 + 2 < in_row_bytes <= top_row.len(), bottom_row.len()`.
                    let (tl0, tl1, tl2, tr0, tr1, tr2, bl0, bl1, bl2, br0, br1, br2) = unsafe {
                        (
                            *tp.add(b0),
                            *tp.add(b0.wrapping_add(1)),
                            *tp.add(b0.wrapping_add(2)),
                            *tp.add(b1),
                            *tp.add(b1.wrapping_add(1)),
                            *tp.add(b1.wrapping_add(2)),
                            *bp.add(b0),
                            *bp.add(b0.wrapping_add(1)),
                            *bp.add(b0.wrapping_add(2)),
                            *bp.add(b1),
                            *bp.add(b1.wrapping_add(1)),
                            *bp.add(b1.wrapping_add(2)),
                        )
                    };
                    let dst = ox.wrapping_mul(3);
                    let diff = (tl0 ^ tr0)
                        | (tl0 ^ bl0)
                        | (tl0 ^ br0)
                        | (tl1 ^ tr1)
                        | (tl1 ^ bl1)
                        | (tl1 ^ br1)
                        | (tl2 ^ tr2)
                        | (tl2 ^ bl2)
                        | (tl2 ^ br2);
                    if diff == 0 {
                        row[dst] = tl0;
                        row[dst.wrapping_add(1)] = tl1;
                        row[dst.wrapping_add(2)] = tl2;
                    } else {
                        let top0 = f64::from(tl0) * wx0 + f64::from(tr0) * wx;
                        let bot0 = f64::from(bl0) * wx0 + f64::from(br0) * wx;
                        row[dst] = (top0 * wy0 + bot0 * wy).round().clamp(0.0, 255.0) as u8;

                        let top1 = f64::from(tl1) * wx0 + f64::from(tr1) * wx;
                        let bot1 = f64::from(bl1) * wx0 + f64::from(br1) * wx;
                        row[dst.wrapping_add(1)] =
                            (top1 * wy0 + bot1 * wy).round().clamp(0.0, 255.0) as u8;

                        let top2 = f64::from(tl2) * wx0 + f64::from(tr2) * wx;
                        let bot2 = f64::from(bl2) * wx0 + f64::from(br2) * wx;
                        row[dst.wrapping_add(2)] =
                            (top2 * wy0 + bot2 * wy).round().clamp(0.0, 255.0) as u8;
                    }
                    ox = ox.wrapping_add(1);
                }
            });
        output
    }

    fn area_average_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        let x_taps = crate::gray::AreaTaps::new(self.width, out_width);
        let y_taps = crate::gray::AreaTaps::new(self.height, out_height);
        let area = self.width as u64 * self.height as u64;
        // Exact reciprocal multiplier for `n / area` when `n <= 255 * area` and `2 <= area < 2^28`:
        // `m = ceil(2^64 / area) < 2^64` fits in `u64`, so `(n * m) >> 64` compiles to a single
        // `umulh`/`mul` instruction and equals `n / area` exactly.
        const MAX_FAST_DIV_AREA: u64 = 1u64 << 28;
        let fast_recip: Option<u64> = if (2..MAX_FAST_DIV_AREA).contains(&area) {
            Some((1u128 << 64).div_ceil(u128::from(area)) as u64)
        } else {
            None
        };
        let div_area = |sum: u64| -> u8 {
            if let Some(m) = fast_recip {
                ((u128::from(sum) * u128::from(m)) >> 64) as u8
            } else if area == 1 {
                sum as u8
            } else {
                (sum / area) as u8
            }
        };
        let mut output = Self::new(out_width, out_height, [0; 3]);
        if (self.height as u64) <= u64::from(u32::MAX) / 255 {
            output
                .data_mut()
                .par_chunks_mut(out_width * 3)
                .enumerate()
                .for_each_init(
                    || vec![0u32; self.width * 3],
                    |columns, (output_y, row)| {
                        columns.fill(0);
                        crate::gray::accumulate_rows_u32(columns, y_taps.get(output_y), |y| {
                            self.row(y)
                        });
                        for (ox, target) in row.chunks_exact_mut(3).enumerate() {
                            let (first, weights) = x_taps.get(ox);
                            let mut s0 = 0u64;
                            let mut s1 = 0u64;
                            let mut s2 = 0u64;
                            let mut base = first.wrapping_mul(3);
                            for &weight in weights {
                                s0 = s0.wrapping_add(weight.wrapping_mul(u64::from(columns[base])));
                                s1 = s1.wrapping_add(
                                    weight.wrapping_mul(u64::from(columns[base.wrapping_add(1)])),
                                );
                                s2 = s2.wrapping_add(
                                    weight.wrapping_mul(u64::from(columns[base.wrapping_add(2)])),
                                );
                                base = base.wrapping_add(3);
                            }
                            target[0] = div_area(s0);
                            target[1] = div_area(s1);
                            target[2] = div_area(s2);
                        }
                    },
                );
        } else {
            output
                .data_mut()
                .par_chunks_mut(out_width * 3)
                .enumerate()
                .for_each_init(
                    || vec![0u64; self.width * 3],
                    |columns, (output_y, row)| {
                        columns.fill(0);
                        crate::gray::accumulate_rows(columns, y_taps.get(output_y), |y| {
                            self.row(y)
                        });
                        for (ox, target) in row.chunks_exact_mut(3).enumerate() {
                            let (first, weights) = x_taps.get(ox);
                            let mut s0 = 0u64;
                            let mut s1 = 0u64;
                            let mut s2 = 0u64;
                            let mut base = first.wrapping_mul(3);
                            for &weight in weights {
                                s0 = s0.wrapping_add(weight.wrapping_mul(columns[base]));
                                s1 = s1.wrapping_add(
                                    weight.wrapping_mul(columns[base.wrapping_add(1)]),
                                );
                                s2 = s2.wrapping_add(
                                    weight.wrapping_mul(columns[base.wrapping_add(2)]),
                                );
                                base = base.wrapping_add(3);
                            }
                            target[0] = div_area(s0);
                            target[1] = div_area(s1);
                            target[2] = div_area(s2);
                        }
                    },
                );
        }
        output
    }
}

/// Branchless AArch64 NEON `float64x2_t` bilinear RGB row kernel (2 pixels/iter).
///
/// Uses separate IEEE-754 `vmulq_f64` + `vaddq_f64` (no FMA contraction) and
/// hardware `vrndaq_f64` (round-half-away-from-zero), guaranteeing bit-identical
/// results to scalar `f64` interpolation while avoiding branch mispredictions on
/// textured or IW44 backgrounds.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
unsafe fn bilinear_rgb_row_neon(
    tp: *const u8,
    bp: *const u8,
    row: &mut [u8],
    x_map: &[(usize, usize, f64, f64)],
    in_row_bytes: usize,
    wy0: f64,
    wy: f64,
) -> usize {
    use core::arch::aarch64::{
        vaddq_f64, vcvtq_u64_f64, vdupq_n_f64, vgetq_lane_u64, vld1q_f64, vmaxq_f64, vminq_f64,
        vmulq_f64, vrndaq_f64,
    };

    let out_w = x_map.len();
    debug_assert_eq!(row.len(), out_w * 3);
    let pairs = out_w / 2;
    let wy0_v = vdupq_n_f64(wy0);
    let wy_v = vdupq_n_f64(wy);
    let v0 = vdupq_n_f64(0.0);
    let v255 = vdupq_n_f64(255.0);
    let out_ptr = row.as_mut_ptr();

    for p in 0..pairs {
        let i0 = p.wrapping_mul(2);
        let (a0, a1, wx0_a, wx_a) = *x_map.get_unchecked(i0);
        let (b0, b1, wx0_b, wx_b) = *x_map.get_unchecked(i0.wrapping_add(1));
        debug_assert!(
            a0 + 2 < in_row_bytes
                && a1 + 2 < in_row_bytes
                && b0 + 2 < in_row_bytes
                && b1 + 2 < in_row_bytes
        );

        let tl0_a = *tp.add(a0);
        let tl1_a = *tp.add(a0.wrapping_add(1));
        let tl2_a = *tp.add(a0.wrapping_add(2));
        let tr0_a = *tp.add(a1);
        let tr1_a = *tp.add(a1.wrapping_add(1));
        let tr2_a = *tp.add(a1.wrapping_add(2));
        let bl0_a = *bp.add(a0);
        let bl1_a = *bp.add(a0.wrapping_add(1));
        let bl2_a = *bp.add(a0.wrapping_add(2));
        let br0_a = *bp.add(a1);
        let br1_a = *bp.add(a1.wrapping_add(1));
        let br2_a = *bp.add(a1.wrapping_add(2));

        let tl0_b = *tp.add(b0);
        let tl1_b = *tp.add(b0.wrapping_add(1));
        let tl2_b = *tp.add(b0.wrapping_add(2));
        let tr0_b = *tp.add(b1);
        let tr1_b = *tp.add(b1.wrapping_add(1));
        let tr2_b = *tp.add(b1.wrapping_add(2));
        let bl0_b = *bp.add(b0);
        let bl1_b = *bp.add(b0.wrapping_add(1));
        let bl2_b = *bp.add(b0.wrapping_add(2));
        let br0_b = *bp.add(b1);
        let br1_b = *bp.add(b1.wrapping_add(1));
        let br2_b = *bp.add(b1.wrapping_add(2));

        let dst = out_ptr.add(p.wrapping_mul(6));
        let diff_a = (tl0_a ^ tr0_a)
            | (tl0_a ^ bl0_a)
            | (tl0_a ^ br0_a)
            | (tl1_a ^ tr1_a)
            | (tl1_a ^ bl1_a)
            | (tl1_a ^ br1_a)
            | (tl2_a ^ tr2_a)
            | (tl2_a ^ bl2_a)
            | (tl2_a ^ br2_a);
        let diff_b = (tl0_b ^ tr0_b)
            | (tl0_b ^ bl0_b)
            | (tl0_b ^ br0_b)
            | (tl1_b ^ tr1_b)
            | (tl1_b ^ bl1_b)
            | (tl1_b ^ br1_b)
            | (tl2_b ^ tr2_b)
            | (tl2_b ^ bl2_b)
            | (tl2_b ^ br2_b);
        if (diff_a | diff_b) == 0 {
            *dst = tl0_a;
            *dst.add(1) = tl1_a;
            *dst.add(2) = tl2_a;
            *dst.add(3) = tl0_b;
            *dst.add(4) = tl1_b;
            *dst.add(5) = tl2_b;
            continue;
        }

        let wx0_arr = [wx0_a, wx0_b];
        let wx_arr = [wx_a, wx_b];
        let wx0_v = vld1q_f64(wx0_arr.as_ptr());
        let wx_v = vld1q_f64(wx_arr.as_ptr());

        macro_rules! interp_pair {
            ($tla:expr, $tlb:expr, $tra:expr, $trb:expr, $bla:expr, $blb:expr, $bra:expr, $brb:expr) => {{
                let tl = [f64::from($tla), f64::from($tlb)];
                let tr = [f64::from($tra), f64::from($trb)];
                let bl = [f64::from($bla), f64::from($blb)];
                let br = [f64::from($bra), f64::from($brb)];
                let top = vaddq_f64(
                    vmulq_f64(vld1q_f64(tl.as_ptr()), wx0_v),
                    vmulq_f64(vld1q_f64(tr.as_ptr()), wx_v),
                );
                let bot = vaddq_f64(
                    vmulq_f64(vld1q_f64(bl.as_ptr()), wx0_v),
                    vmulq_f64(vld1q_f64(br.as_ptr()), wx_v),
                );
                let blended = vaddq_f64(vmulq_f64(top, wy0_v), vmulq_f64(bot, wy_v));
                let clamped = vminq_f64(vmaxq_f64(vrndaq_f64(blended), v0), v255);
                vcvtq_u64_f64(clamped)
            }};
        }

        let r = interp_pair!(tl0_a, tl0_b, tr0_a, tr0_b, bl0_a, bl0_b, br0_a, br0_b);
        let g = interp_pair!(tl1_a, tl1_b, tr1_a, tr1_b, bl1_a, bl1_b, br1_a, br1_b);
        let b = interp_pair!(tl2_a, tl2_b, tr2_a, tr2_b, bl2_a, bl2_b, br2_a, br2_b);
        *dst = vgetq_lane_u64::<0>(r) as u8;
        *dst.add(1) = vgetq_lane_u64::<0>(g) as u8;
        *dst.add(2) = vgetq_lane_u64::<0>(b) as u8;
        *dst.add(3) = vgetq_lane_u64::<1>(r) as u8;
        *dst.add(4) = vgetq_lane_u64::<1>(g) as u8;
        *dst.add(5) = vgetq_lane_u64::<1>(b) as u8;
    }
    pairs.wrapping_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_horizontal_reduction_integrates_partial_pixel_coverage() {
        let source = RgbImage::from_vec(3, 1, vec![0, 0, 0, 255, 255, 255, 255, 255, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(2, 1).data(),
            &[85, 85, 85, 255, 255, 255],
            "RGB reduction must integrate the half-covered white pixel"
        );
    }

    #[test]
    fn fractional_vertical_reduction_preserves_symmetric_tones() {
        let source = RgbImage::from_vec(1, 3, vec![255, 255, 255, 0, 0, 0, 255, 255, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(1, 2).data(),
            &[170; 6],
            "RGB reduction must preserve the symmetry of a white-black-white column"
        );
    }

    #[test]
    fn construction_rows_and_mutation_match_the_scan_cleanup_type() {
        let mut image = RgbImage::new(2, 2, [17, 34, 51]);

        assert_eq!(image.width(), 2);
        assert_eq!(image.height(), 2);
        assert_eq!(
            image.data(),
            &[17, 34, 51, 17, 34, 51, 17, 34, 51, 17, 34, 51]
        );
        assert_eq!(image.row(1), &[17, 34, 51, 17, 34, 51]);
        assert_eq!(image.get(1, 0), [17, 34, 51]);
        image.set(1, 0, [7, 8, 9]);
        image.data_mut()[0..3].copy_from_slice(&[1, 2, 3]);
        assert_eq!(image.row(0), &[1, 2, 3, 7, 8, 9]);
    }

    #[test]
    fn from_vec_requires_an_exact_packed_rgb_buffer() {
        let pixels = vec![1, 2, 3, 4, 5, 6];

        assert_eq!(
            RgbImage::from_vec(2, 1, pixels.clone()).unwrap().data(),
            pixels
        );
        assert!(RgbImage::from_vec(2, 1, vec![1, 2, 3, 4, 5]).is_none());
        assert!(RgbImage::from_vec(usize::MAX, 2, Vec::new()).is_none());
    }

    #[test]
    fn uniform_gray_fill_fast_path_matches_channel_copy() {
        for fill in [[0, 0, 0], [128, 128, 128], [255, 255, 255], [12, 34, 56]] {
            let image = RgbImage::new(5, 3, fill);
            assert_eq!(image.data().len(), 5 * 3 * 3);
            for y in 0..3 {
                for x in 0..5 {
                    assert_eq!(image.get(x, y), fill);
                }
            }
            assert!(RgbImage::new(0, 4, fill).data().is_empty());
            assert!(RgbImage::new(4, 0, fill).data().is_empty());
        }
    }

    fn reference_resample_rgb(source: &RgbImage, out_width: usize, out_height: usize) -> RgbImage {
        let reference_area = |img: &RgbImage, ow: usize, oh: usize| -> RgbImage {
            let x_taps = crate::gray::AreaTaps::new(img.width(), ow);
            let y_taps = crate::gray::AreaTaps::new(img.height(), oh);
            let area = img.width() as u64 * img.height() as u64;
            let mut out = RgbImage::new(ow, oh, [0; 3]);
            for oy in 0..oh {
                let (y_first, y_weights) = y_taps.get(oy);
                let mut cols = vec![0u64; img.width() * 3];
                for (dy, &yw) in y_weights.iter().enumerate() {
                    let row = img.row(y_first + dy);
                    for (acc, &px) in cols.iter_mut().zip(row) {
                        *acc += yw * u64::from(px);
                    }
                }
                for ox in 0..ow {
                    let (x_first, x_weights) = x_taps.get(ox);
                    let mut rgb = [0u8; 3];
                    for ch in 0..3 {
                        let mut sum = 0u64;
                        for (dx, &xw) in x_weights.iter().enumerate() {
                            sum += xw * cols[(x_first + dx) * 3 + ch];
                        }
                        rgb[ch] = (sum / area) as u8;
                    }
                    out.set(ox, oy, rgb);
                }
            }
            out
        };
        if source.width() == out_width && source.height() == out_height {
            return source.clone();
        }
        if out_width <= source.width() && out_height <= source.height() {
            return reference_area(source, out_width, out_height);
        }
        let inter = if out_width < source.width() {
            Cow::Owned(reference_area(source, out_width, source.height()))
        } else if out_height < source.height() {
            Cow::Owned(reference_area(source, source.width(), out_height))
        } else {
            Cow::Borrowed(source)
        };
        let x_map = crate::gray::axis_samples(inter.width(), out_width);
        let y_map = crate::gray::axis_samples(inter.height(), out_height);
        let mut out = RgbImage::new(out_width, out_height, [0; 3]);
        for (oy, &(y0, y1, wy)) in y_map.iter().enumerate() {
            let top_row = inter.row(y0);
            let bot_row = inter.row(y1);
            for (ox, &(x0, x1, wx)) in x_map.iter().enumerate() {
                let mut rgb = [0u8; 3];
                for ch in 0..3 {
                    let tl = f64::from(top_row[x0 * 3 + ch]);
                    let tr = f64::from(top_row[x1 * 3 + ch]);
                    let bl = f64::from(bot_row[x0 * 3 + ch]);
                    let br = f64::from(bot_row[x1 * 3 + ch]);
                    let top = tl * (1.0 - wx) + tr * wx;
                    let bot = bl * (1.0 - wx) + br * wx;
                    rgb[ch] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
                }
                out.set(ox, oy, rgb);
            }
        }
        out
    }

    #[test]
    fn resample_matches_reference_bit_for_bit_across_modes() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u8 = || -> u8 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 32) as u8
        };
        for &(sw, sh, ow, oh) in &[
            (1, 1, 1, 1),
            (1, 1, 7, 5),
            (7, 5, 1, 1),
            (13, 17, 29, 31), // pure upscale
            (29, 31, 13, 17), // pure downscale
            (23, 11, 13, 29), // shrink X, grow Y
            (11, 23, 29, 13), // grow X, shrink Y
            (37, 29, 19, 13), // odd prime downscale
            (16, 16, 48, 48), // integer upscale
            (48, 32, 16, 16), // integer downscale
        ] {
            let mut data = Vec::with_capacity(sw * sh * 3);
            for y in 0..sh {
                for x in 0..sw {
                    // Mix solid regions (hitting the uniform fast path) and noisy edges.
                    if x < sw / 3 && y < sh / 2 {
                        data.extend_from_slice(&[255, 255, 255]);
                    } else if x >= (2 * sw) / 3 && y >= sh / 2 {
                        let v = ((x + y) & 1) as u8 * 255;
                        data.extend_from_slice(&[v, v, v]);
                    } else {
                        data.push(next_u8());
                        data.push(next_u8());
                        data.push(next_u8());
                    }
                }
            }
            let src = RgbImage::from_vec(sw, sh, data).unwrap();
            let got = src.resample_to_dimensions(ow, oh);
            let expected = reference_resample_rgb(&src, ow, oh);
            assert_eq!(
                got.data(),
                expected.data(),
                "mismatch for {sw}x{sh} -> {ow}x{oh}"
            );
            // Whole, unaligned, last column and row, and the far corner.
            for (x, y, w, h) in [
                (0, 0, ow, oh),
                (ow / 3, oh / 3, ow.div_ceil(2), oh.div_ceil(2)),
                (ow - 1, 0, 1, oh),
                (0, oh - 1, ow, 1),
                (ow - ow.min(7), oh - oh.min(5), ow.min(7), oh.min(5)),
            ] {
                let region = src.resample_region((ow, oh), (x, y), (w, h));
                for row in 0..h {
                    assert_eq!(
                        region.row(row),
                        &expected.row(y + row)[x * 3..(x + w) * 3],
                        "region {x},{y} {w}x{h} of {sw}x{sh} -> {ow}x{oh}"
                    );
                }
            }
        }
    }
}
