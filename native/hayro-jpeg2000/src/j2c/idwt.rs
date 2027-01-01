use alloc::vec;
use alloc::vec::Vec;

use super::build::{Decomposition, SubBand};
use super::codestream::WaveletTransform;
use super::decode::{DecompositionStorage, TileDecodeContext};
use super::rect::IntRect;
use crate::cancel::Cancel;
use crate::error::Result;
use crate::j2c::Header;
use crate::math::{self, Level, SIMD_WIDTH, Simd, dispatch, f32x8};

pub(crate) struct IDWTOutput {
    pub(crate) coefficients: Vec<f32>,
    pub(crate) rect: IntRect,
}

impl Default for IDWTOutput {
    fn default() -> Self {
        Self {
            coefficients: vec![],
            rect: IntRect::from_ltrb(0, 0, u32::MAX, u32::MAX),
        }
    }
}

struct IDWTTempOutput {
    rect: IntRect,
}

pub(crate) fn apply(
    storage: &DecompositionStorage<'_>,
    tile_ctx: &mut TileDecodeContext,
    component_idx: usize,
    header: &Header,
    transform: WaveletTransform,
    cancel: Cancel<'_>,
) -> Result<()> {
    let tile_decompositions = &storage.tile_decompositions[component_idx];

    let mut decompositions = &storage.decompositions[tile_decompositions.decompositions.clone()];
    decompositions = &decompositions[..decompositions
        .len()
        .saturating_sub(header.skipped_resolution_levels as usize)];
    let ll_sub_band = &storage.sub_bands[tile_decompositions.first_ll_sub_band];

    let (scratch_buf, output, low_buf, high_buf, vstrip_buf) = (
        &mut tile_ctx.idwt_scratch_buffer,
        &mut tile_ctx.idwt_output,
        &mut tile_ctx.idwt_low_buffer,
        &mut tile_ctx.idwt_high_buffer,
        &mut tile_ctx.idwt_vstrip_buffer,
    );

    if decompositions.is_empty() {
        output.coefficients.clear();
        output
            .coefficients
            .extend_from_slice(&storage.coefficients[ll_sub_band.coefficients.clone()]);

        output.rect = ll_sub_band.rect;

        return Ok(());
    }

    let mut max_out_len = 0_usize;
    let mut max_scratch_len = 0_usize;
    let mut target_scratch = decompositions.len().is_multiple_of(2);
    for decomposition in decompositions {
        let area = decomposition.rect.width() as usize * decomposition.rect.height() as usize;
        if target_scratch {
            max_scratch_len = max_scratch_len.max(area);
        } else {
            max_out_len = max_out_len.max(area);
        }
        target_scratch = !target_scratch;
    }

    let ensure_buf = |buf: &mut Vec<f32>, needed: usize| -> Result<()> {
        if buf.len() < needed {
            cancel.check()?;
            if buf.capacity() < needed {
                // Request pre-zeroed memory from the OS (calloc) to avoid eager user-space memset.
                *buf = vec![0.0; needed];
            } else {
                cancel.resize(buf, needed)?;
            }
        }
        Ok(())
    };

    ensure_buf(&mut output.coefficients, max_out_len)?;
    if max_scratch_len > 0 {
        ensure_buf(scratch_buf, max_scratch_len)?;
    }

    // Start with the buffer that makes the last decomposition land in `coefficients`.
    let mut use_scratch = decompositions.len().is_multiple_of(2);

    let mut temp_output = filter_2d(
        IDWTInput::from_sub_band(ll_sub_band, storage),
        if use_scratch {
            scratch_buf
        } else {
            &mut output.coefficients
        },
        &decompositions[0],
        header.rows_below((decompositions.len() - 1) as u8),
        transform,
        storage,
        low_buf,
        high_buf,
        vstrip_buf,
        cancel,
    )?;

    for (level, decomposition) in decompositions.iter().enumerate().skip(1) {
        use_scratch = !use_scratch;
        let rows = header.rows_below((decompositions.len() - 1 - level) as u8);

        temp_output = if use_scratch {
            filter_2d(
                IDWTInput::from_output(&output.coefficients),
                scratch_buf,
                decomposition,
                rows,
                transform,
                storage,
                low_buf,
                high_buf,
                vstrip_buf,
                cancel,
            )?
        } else {
            filter_2d(
                IDWTInput::from_output(scratch_buf),
                &mut output.coefficients,
                decomposition,
                rows,
                transform,
                storage,
                low_buf,
                high_buf,
                vstrip_buf,
                cancel,
            )?
        };
    }

    let final_len = temp_output.rect.width() as usize * temp_output.rect.height() as usize;
    output.coefficients.truncate(final_len);
    output.rect = temp_output.rect;

    Ok(())
}

struct IDWTInput<'a> {
    coefficients: &'a [f32],
}

impl<'a> IDWTInput<'a> {
    fn from_sub_band(sub_band: &'a SubBand, storage: &'a DecompositionStorage<'_>) -> Self {
        IDWTInput {
            coefficients: &storage.coefficients[sub_band.coefficients.clone()],
        }
    }

    fn from_output(coefficients: &'a [f32]) -> Self {
        IDWTInput { coefficients }
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_2d(
    input: IDWTInput<'_>,
    coefficients: &mut [f32],
    decomposition: &Decomposition,
    wanted: core::ops::Range<u32>,
    transform: WaveletTransform,
    storage: &DecompositionStorage<'_>,
    low_buf: &mut Vec<f32>,
    high_buf: &mut Vec<f32>,
    vstrip_buf: &mut Vec<f32>,
    cancel: Cancel<'_>,
) -> Result<IDWTTempOutput> {
    let rect = decomposition.rect;
    let width = rect.width() as usize;
    let height = rect.height() as usize;
    let output = IDWTTempOutput { rect };
    if width == 0 || height == 0 {
        return Ok(output);
    }
    let dst = &mut coefficients[..width * height];
    let filter = |start: usize,
                  dst: &mut [f32],
                  low_buf: &mut Vec<f32>,
                  high_buf: &mut Vec<f32>,
                  vstrip_buf: &mut Vec<f32>| {
        let mut band = rect;
        band.y0 += start as u32;
        band.y1 = band.y0 + (dst.len() / width) as u32;
        dispatch!(Level::new(), simd => {
            interleave_and_filter_horizontal(
                simd, input.coefficients, start / 2, dst, decomposition, transform,
                storage, low_buf, high_buf, cancel,
            )?;
            filter_vertical(simd, dst, band, transform, vstrip_buf, cancel)
        })
    };

    #[cfg(all(feature = "std", not(target_family = "wasm")))]
    if dst.len() > 1 << 20
        && width <= 16_384
        && scan_primitives::parallel::current_num_threads() > 1
    {
        use scan_primitives::parallel::prelude::*;

        // Keep about 1 MiB of rows per worker. Even starts preserve the low/high
        // phase. Each of the four 9/7 lifting steps reads one neighbouring row,
        // so four extra rows on each side isolate the result from the band edges.
        let rows = 2 * ((1 << 17) / width);
        let top = (wanted.start.saturating_sub(rect.y0) as usize).min(height) & !1;
        let bottom = (wanted.end.saturating_sub(rect.y0) as usize).clamp(top, height);
        dst[top * width..bottom * width]
            .par_chunks_mut(rows * width)
            .enumerate()
            .try_for_each_init(
                || {
                    (
                        Vec::with_capacity((rows + 8) * width),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    )
                },
                |(buf, low, high, strip), (index, out)| -> Result<()> {
                    cancel.check()?;
                    let first = top + index * rows;
                    let start = first.saturating_sub(4);
                    let end = (first + out.len() / width + 4).min(height);
                    buf.resize((end - start) * width, 0.0);
                    filter(start, buf, low, high, strip)?;
                    let offset = (first - start) * width;
                    out.copy_from_slice(&buf[offset..offset + out.len()]);
                    Ok(())
                },
            )?;
        return Ok(output);
    }

    filter(0, dst, low_buf, high_buf, vstrip_buf)?;
    Ok(output)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn interleave_and_filter_horizontal<S: Simd>(
    simd: S,
    ll: &[f32],
    first_pair: usize,
    coefficients: &mut [f32],
    decomposition: &Decomposition,
    transform: WaveletTransform,
    storage: &DecompositionStorage<'_>,
    low_buf: &mut Vec<f32>,
    high_buf: &mut Vec<f32>,
    cancel: Cancel<'_>,
) -> Result<()> {
    let IntRect {
        x0: u0,
        x1: u1,
        y0: v0,
        ..
    } = decomposition.rect;
    let width = decomposition.rect.width() as usize;

    let [hl, lh, hh] = decomposition
        .sub_bands
        .map(|idx| &storage.coefficients[storage.sub_bands[idx].coefficients.clone()]);

    let num_low = (u1.div_ceil(2) - u0.div_ceil(2)) as usize;
    let num_high = (u1 / 2 - u0 / 2) as usize;
    low_buf.resize(num_low + 2, 0.0);
    high_buf.resize(num_high + 2, 0.0);
    let mut filter = HorizontalFilter {
        transform,
        low_first: u0.is_multiple_of(2),
        num_low,
        num_high,
        low: &mut low_buf[..num_low + 2],
        high: &mut high_buf[..num_high + 2],
    };

    let (first_low_row, first_high_row) = if v0.is_multiple_of(2) { (0, 1) } else { (1, 0) };
    filter.filter_rows(
        simd,
        &ll[first_pair * num_low..],
        &hl[first_pair * num_high..],
        coefficients
            .chunks_exact_mut(width)
            .skip(first_low_row)
            .step_by(2),
        cancel,
    )?;
    filter.filter_rows(
        simd,
        &lh[first_pair * num_low..],
        &hh[first_pair * num_high..],
        coefficients
            .chunks_exact_mut(width)
            .skip(first_high_row)
            .step_by(2),
        cancel,
    )
}

struct HorizontalFilter<'a> {
    transform: WaveletTransform,
    low_first: bool,
    num_low: usize,
    num_high: usize,
    low: &'a mut [f32],
    high: &'a mut [f32],
}

impl HorizontalFilter<'_> {
    #[inline(always)]
    fn filter_rows<'a, S: Simd>(
        &mut self,
        simd: S,
        low_band: &[f32],
        high_band: &[f32],
        rows: impl Iterator<Item = &'a mut [f32]>,
        cancel: Cancel<'_>,
    ) -> Result<()> {
        let fuse_97_scale =
            self.transform == WaveletTransform::Irreversible97 && self.num_low + self.num_high > 1;

        for (v, row) in rows.enumerate() {
            cancel.check()?;

            if fuse_97_scale {
                copy_and_scale(
                    simd,
                    &low_band[v * self.num_low..][..self.num_low],
                    &mut self.low[1..=self.num_low],
                    KAPPA,
                );
                copy_and_scale(
                    simd,
                    &high_band[v * self.num_high..][..self.num_high],
                    &mut self.high[1..=self.num_high],
                    TWO_INV_KAPPA,
                );
                filter_97i_lifting(simd, self)?;
            } else {
                self.low[1..=self.num_low]
                    .copy_from_slice(&low_band[v * self.num_low..][..self.num_low]);
                self.high[1..=self.num_high]
                    .copy_from_slice(&high_band[v * self.num_high..][..self.num_high]);

                filter_1d(simd, self.transform, self)?;
            }

            let low = &self.low[1..=self.num_low];
            let high = &self.high[1..=self.num_high];

            if self.low_first {
                interleave_row(simd, low, high, row);
            } else {
                interleave_row(simd, high, low, row);
            }
        }

        Ok(())
    }
}

impl<S: Simd> Lifting<S> for HorizontalFilter<'_> {
    #[inline(always)]
    fn num_samples(&self) -> usize {
        self.num_low + self.num_high
    }

    #[inline(always)]
    fn scale_low(&mut self, simd: S, factor: f32) -> Result<()> {
        scale(simd, &mut self.low[1..=self.num_low], factor);

        Ok(())
    }

    #[inline(always)]
    fn scale_high(&mut self, simd: S, factor: f32) -> Result<()> {
        scale(simd, &mut self.high[1..=self.num_high], factor);

        Ok(())
    }

    #[inline(always)]
    fn lift_low(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        let offset = usize::from(self.low_first);
        lift_band(
            simd,
            &mut self.low,
            &mut self.high,
            offset,
            f_simd,
            f_scalar,
        );

        Ok(())
    }

    #[inline(always)]
    fn lift_high(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        let offset = usize::from(!self.low_first);
        lift_band(
            simd,
            &mut self.high,
            &mut self.low,
            offset,
            f_simd,
            f_scalar,
        );

        Ok(())
    }
}

// Both bands have one sample of padding on each side.
#[inline(always)]
fn lift_band<S: Simd>(
    simd: S,
    target: &mut [f32],
    source: &mut [f32],
    offset: usize,
    f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
    f_scalar: impl Fn(f32, f32, f32) -> f32,
) {
    let last = source.len() - 1;
    source[0] = source[1];
    source[last] = source[last - 1];

    let len = target.len() - 2;
    let target = &mut target[1..][..len];
    let left = &source[1 - offset..][..len];
    let right = &source[2 - offset..][..len];

    lift_samples(simd, target, left, right, f_simd, f_scalar);
}

#[inline(always)]
fn interleave_row<S: Simd>(simd: S, first: &[f32], second: &[f32], output: &mut [f32]) {
    let num_pairs = first.len().min(second.len());
    let (first_chunks, first_rest) = first[..num_pairs].as_chunks::<SIMD_WIDTH>();
    let (second_chunks, second_rest) = second[..num_pairs].as_chunks::<SIMD_WIDTH>();
    let (output_chunks, output_rest) =
        output[..num_pairs * 2].as_chunks_mut::<{ 2 * SIMD_WIDTH }>();

    for ((f, s), out) in first_chunks.iter().zip(second_chunks).zip(output_chunks) {
        let f = f32x8::from_slice(simd, f);
        let s = f32x8::from_slice(simd, s);
        let (low, high) = out.split_at_mut(SIMD_WIDTH);
        f.zip_low(s).store(low);
        f.zip_high(s).store(high);
    }

    let (output_pairs, _) = output_rest.as_chunks_mut::<2>();
    for ((f, s), out) in first_rest.iter().zip(second_rest).zip(output_pairs) {
        *out = [*f, *s];
    }

    if first.len() > num_pairs {
        output[num_pairs * 2] = first[num_pairs];
    }
}

const VSTRIP_WIDTH: usize = 2 * SIMD_WIDTH;

#[inline(always)]
fn filter_vertical<S: Simd>(
    simd: S,
    coefficients: &mut [f32],
    rect: IntRect,
    transform: WaveletTransform,
    vstrip_buf: &mut Vec<f32>,
    cancel: Cancel<'_>,
) -> Result<()> {
    let width = rect.width() as usize;
    let height = rect.height() as usize;
    let low_first = rect.y0.is_multiple_of(2);

    // Process 16 columns (64 B cache line) at a time in a contiguous strip with 1 padded
    // top/bottom row so all vertical lifting passes stay in L1D with branchless boundaries.
    if width >= VSTRIP_WIDTH && height >= 16 && width * height >= 8192 {
        filter_vertical_strip(
            simd,
            coefficients,
            width,
            height,
            low_first,
            transform,
            vstrip_buf,
            cancel,
        )
    } else {
        filter_vertical_direct(
            simd,
            coefficients,
            width,
            height,
            low_first,
            transform,
            cancel,
        )
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn filter_vertical_strip<S: Simd>(
    simd: S,
    coefficients: &mut [f32],
    width: usize,
    height: usize,
    low_first: bool,
    transform: WaveletTransform,
    vstrip_buf: &mut Vec<f32>,
    cancel: Cancel<'_>,
) -> Result<()> {
    let strip_len = (height + 2) * VSTRIP_WIDTH;
    if vstrip_buf.len() < strip_len {
        vstrip_buf.resize(strip_len, 0.0);
    }
    let strip = &mut vstrip_buf[..strip_len];
    let full_strips = width / VSTRIP_WIDTH;
    let fuse_97 = transform == WaveletTransform::Irreversible97;
    let (f_even, f_odd) = if low_first {
        (f32x8::splat(simd, KAPPA), f32x8::splat(simd, TWO_INV_KAPPA))
    } else {
        (f32x8::splat(simd, TWO_INV_KAPPA), f32x8::splat(simd, KAPPA))
    };

    for sx in 0..full_strips {
        cancel.check()?;
        let col = sx * VSTRIP_WIDTH;
        let rows = strip.as_chunks_mut::<VSTRIP_WIDTH>().0;
        if fuse_97 {
            let mut r = 0;
            while r + 1 < height {
                let s0 = &coefficients[r * width + col..][..VSTRIP_WIDTH];
                let d0 = &mut rows[r + 1];
                (f32x8::from_slice(simd, &s0[..SIMD_WIDTH]) * f_even).store(&mut d0[..SIMD_WIDTH]);
                (f32x8::from_slice(simd, &s0[SIMD_WIDTH..]) * f_even).store(&mut d0[SIMD_WIDTH..]);

                let s1 = &coefficients[(r + 1) * width + col..][..VSTRIP_WIDTH];
                let d1 = &mut rows[r + 2];
                (f32x8::from_slice(simd, &s1[..SIMD_WIDTH]) * f_odd).store(&mut d1[..SIMD_WIDTH]);
                (f32x8::from_slice(simd, &s1[SIMD_WIDTH..]) * f_odd).store(&mut d1[SIMD_WIDTH..]);
                r += 2;
            }
            if r < height {
                let s0 = &coefficients[r * width + col..][..VSTRIP_WIDTH];
                let d0 = &mut rows[r + 1];
                (f32x8::from_slice(simd, &s0[..SIMD_WIDTH]) * f_even).store(&mut d0[..SIMD_WIDTH]);
                (f32x8::from_slice(simd, &s0[SIMD_WIDTH..]) * f_even).store(&mut d0[SIMD_WIDTH..]);
            }
            let mut vf = VerticalStrip16 {
                strip,
                height,
                low_first,
            };
            filter_97i_lifting(simd, &mut vf)?;
        } else {
            for (r, dst) in rows[1..=height].iter_mut().enumerate() {
                dst.copy_from_slice(&coefficients[r * width + col..][..VSTRIP_WIDTH]);
            }
            let mut vf = VerticalStrip16 {
                strip,
                height,
                low_first,
            };
            filter_53r(simd, &mut vf)?;
        }
        let rows = strip.as_chunks::<VSTRIP_WIDTH>().0;
        for (r, src) in rows[1..=height].iter().enumerate() {
            coefficients[r * width + col..][..VSTRIP_WIDTH].copy_from_slice(src);
        }
    }

    let rem = width - full_strips * VSTRIP_WIDTH;
    if rem > 0 {
        let col = full_strips * VSTRIP_WIDTH;
        let rows = strip.as_chunks_mut::<VSTRIP_WIDTH>().0;
        for (r, dst) in rows[1..=height].iter_mut().enumerate() {
            dst[..rem].copy_from_slice(&coefficients[r * width + col..][..rem]);
            dst[rem..].fill(0.0);
            if fuse_97 {
                let f = if r % 2 == 0 { f_even } else { f_odd };
                (f32x8::from_slice(simd, &dst[..SIMD_WIDTH]) * f).store(&mut dst[..SIMD_WIDTH]);
                (f32x8::from_slice(simd, &dst[SIMD_WIDTH..]) * f).store(&mut dst[SIMD_WIDTH..]);
            }
        }
        let mut vf = VerticalStrip16 {
            strip,
            height,
            low_first,
        };
        if fuse_97 {
            filter_97i_lifting(simd, &mut vf)?;
        } else {
            filter_53r(simd, &mut vf)?;
        }
        let rows = strip.as_chunks::<VSTRIP_WIDTH>().0;
        for (r, src) in rows[1..=height].iter().enumerate() {
            coefficients[r * width + col..][..rem].copy_from_slice(&src[..rem]);
        }
    }

    Ok(())
}

#[inline(always)]
fn filter_vertical_direct<S: Simd>(
    simd: S,
    coefficients: &mut [f32],
    width: usize,
    height: usize,
    low_first: bool,
    transform: WaveletTransform,
    cancel: Cancel<'_>,
) -> Result<()> {
    let mut filter = VerticalFilter {
        cancel,
        coefficients,
        width,
        height,
        low_first,
    };

    filter_1d(simd, transform, &mut filter)
}

struct VerticalStrip16<'a> {
    strip: &'a mut [f32],
    height: usize,
    low_first: bool,
}

impl VerticalStrip16<'_> {
    #[inline(always)]
    fn scale_rows<S: Simd>(&mut self, simd: S, first_row: usize, factor: f32) -> Result<()> {
        let factor_v = f32x8::splat(simd, factor);
        let rows = self.strip.as_chunks_mut::<VSTRIP_WIDTH>().0;
        for row in rows[1..=self.height].iter_mut().skip(first_row).step_by(2) {
            (f32x8::from_slice(simd, &row[..SIMD_WIDTH]) * factor_v).store(&mut row[..SIMD_WIDTH]);
            (f32x8::from_slice(simd, &row[SIMD_WIDTH..]) * factor_v).store(&mut row[SIMD_WIDTH..]);
        }
        Ok(())
    }

    #[inline(always)]
    fn lift_rows<S: Simd>(
        &mut self,
        simd: S,
        first_row: usize,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
    ) -> Result<()> {
        let height = self.height;
        let rows = self.strip.as_chunks_mut::<VSTRIP_WIDTH>().0;
        assert!(rows.len() == height + 2 && height >= 2);
        if first_row == 0 {
            rows[0] = rows[2];
        }
        if (height - 1) % 2 == first_row {
            rows[height + 1] = rows[height - 1];
        }
        let mut r = first_row;
        while r < height {
            let [above, curr, below] = &mut rows[r..r + 3] else {
                unreachable!();
            };
            let s0 = f32x8::from_slice(simd, &curr[..SIMD_WIDTH]);
            let l0 = f32x8::from_slice(simd, &above[..SIMD_WIDTH]);
            let r0 = f32x8::from_slice(simd, &below[..SIMD_WIDTH]);
            f_simd(s0, l0, r0).store(&mut curr[..SIMD_WIDTH]);

            let s1 = f32x8::from_slice(simd, &curr[SIMD_WIDTH..]);
            let l1 = f32x8::from_slice(simd, &above[SIMD_WIDTH..]);
            let r1 = f32x8::from_slice(simd, &below[SIMD_WIDTH..]);
            f_simd(s1, l1, r1).store(&mut curr[SIMD_WIDTH..]);
            r += 2;
        }
        Ok(())
    }
}

impl<S: Simd> Lifting<S> for VerticalStrip16<'_> {
    #[inline(always)]
    fn num_samples(&self) -> usize {
        self.height
    }
    #[inline(always)]
    fn scale_low(&mut self, simd: S, factor: f32) -> Result<()> {
        self.scale_rows(simd, usize::from(!self.low_first), factor)
    }
    #[inline(always)]
    fn scale_high(&mut self, simd: S, factor: f32) -> Result<()> {
        self.scale_rows(simd, usize::from(self.low_first), factor)
    }
    #[inline(always)]
    fn lift_low(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        _f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        self.lift_rows(simd, usize::from(!self.low_first), f_simd)
    }
    #[inline(always)]
    fn lift_high(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        _f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        self.lift_rows(simd, usize::from(self.low_first), f_simd)
    }
}

struct VerticalFilter<'a> {
    cancel: Cancel<'a>,
    coefficients: &'a mut [f32],
    width: usize,
    height: usize,
    low_first: bool,
}

impl VerticalFilter<'_> {
    #[inline(always)]
    fn scale_rows<S: Simd>(&mut self, simd: S, first_row: usize, factor: f32) -> Result<()> {
        for row in self
            .coefficients
            .chunks_exact_mut(self.width)
            .skip(first_row)
            .step_by(2)
        {
            self.cancel.check()?;

            scale(simd, row, factor);
        }

        Ok(())
    }

    #[inline(always)]
    fn lift_rows<S: Simd>(
        &mut self,
        simd: S,
        first_row: usize,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        let width = self.width;
        let height = self.height;

        for row in (first_row..height).step_by(2) {
            self.cancel.check()?;

            let above = if row == 0 { 1 } else { row - 1 };
            let below = if row == height - 1 {
                height - 2
            } else {
                row + 1
            };

            let (rows_before, rest) = self.coefficients.split_at_mut(row * width);
            let (current, rows_after) = rest.split_at_mut(width);
            let neighbor = |r: usize| {
                if r < row {
                    &rows_before[r * width..][..width]
                } else {
                    &rows_after[(r - row - 1) * width..][..width]
                }
            };

            lift_samples(
                simd,
                current,
                neighbor(above),
                neighbor(below),
                &f_simd,
                &f_scalar,
            );
        }

        Ok(())
    }
}

impl<S: Simd> Lifting<S> for VerticalFilter<'_> {
    #[inline(always)]
    fn num_samples(&self) -> usize {
        self.height
    }

    #[inline(always)]
    fn scale_low(&mut self, simd: S, factor: f32) -> Result<()> {
        self.scale_rows(simd, usize::from(!self.low_first), factor)
    }

    #[inline(always)]
    fn scale_high(&mut self, simd: S, factor: f32) -> Result<()> {
        self.scale_rows(simd, usize::from(self.low_first), factor)
    }

    #[inline(always)]
    fn lift_low(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        self.lift_rows(simd, usize::from(!self.low_first), f_simd, f_scalar)
    }

    #[inline(always)]
    fn lift_high(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()> {
        self.lift_rows(simd, usize::from(self.low_first), f_simd, f_scalar)
    }
}

trait Lifting<S: Simd> {
    fn num_samples(&self) -> usize;

    fn scale_low(&mut self, simd: S, factor: f32) -> Result<()>;

    fn scale_high(&mut self, simd: S, factor: f32) -> Result<()>;

    fn lift_low(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()>;

    fn lift_high(
        &mut self,
        simd: S,
        f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
        f_scalar: impl Fn(f32, f32, f32) -> f32,
    ) -> Result<()>;
}

#[inline(always)]
fn filter_1d<S: Simd>(
    simd: S,
    transform: WaveletTransform,
    signal: &mut impl Lifting<S>,
) -> Result<()> {
    if signal.num_samples() == 1 {
        return signal.scale_high(simd, 0.5);
    }

    match transform {
        WaveletTransform::Reversible53 => filter_53r(simd, signal),
        WaveletTransform::Irreversible97 => filter_97i(simd, signal),
    }
}

#[inline(always)]
fn filter_53r<S: Simd>(simd: S, signal: &mut impl Lifting<S>) -> Result<()> {
    signal.lift_low(
        simd,
        #[inline(always)]
        |s, left, right| s - ((left + right + 2.0) * 0.25).floor(),
        #[inline(always)]
        |s, left, right| s - math::floor_f32(math::mul_add(left + right, 0.25, 0.5)),
    )?;

    signal.lift_high(
        simd,
        #[inline(always)]
        |s, left, right| s + ((left + right) * 0.5).floor(),
        #[inline(always)]
        |s, left, right| s + math::floor_f32((left + right) * 0.5),
    )?;

    Ok(())
}

const KAPPA: f32 = 1.230_174_105;
// OpenJPEG 2.5.4 BUG_WEIRD_TWO_INVK: 1.625732422f (paired with log2_gain = 0 in dequant).
const TWO_INV_KAPPA: f32 = 1.625_732_422;

#[inline(always)]
fn filter_97i<S: Simd>(simd: S, signal: &mut impl Lifting<S>) -> Result<()> {
    signal.scale_low(simd, KAPPA)?;
    signal.scale_high(simd, TWO_INV_KAPPA)?;
    filter_97i_lifting(simd, signal)
}

#[inline(always)]
fn filter_97i_lifting<S: Simd>(simd: S, signal: &mut impl Lifting<S>) -> Result<()> {
    const NEG_ALPHA: f32 = 1.586_134_342;
    const NEG_BETA: f32 = 0.052_980_118;
    const NEG_GAMMA: f32 = -0.882_911_075;
    const NEG_DELTA: f32 = -0.443_506_852;

    let neg_alpha = f32x8::splat(simd, NEG_ALPHA);
    let neg_beta = f32x8::splat(simd, NEG_BETA);
    let neg_gamma = f32x8::splat(simd, NEG_GAMMA);
    let neg_delta = f32x8::splat(simd, NEG_DELTA);

    signal.lift_low(
        simd,
        #[inline(always)]
        |s, left, right| (left + right).mul_add_exact(neg_delta, s),
        #[inline(always)]
        |s, left, right| math::fma_f32_exact(left + right, NEG_DELTA, s),
    )?;

    signal.lift_high(
        simd,
        #[inline(always)]
        |s, left, right| (left + right).mul_add_exact(neg_gamma, s),
        #[inline(always)]
        |s, left, right| math::fma_f32_exact(left + right, NEG_GAMMA, s),
    )?;

    signal.lift_low(
        simd,
        #[inline(always)]
        |s, left, right| (left + right).mul_add_exact(neg_beta, s),
        #[inline(always)]
        |s, left, right| math::fma_f32_exact(left + right, NEG_BETA, s),
    )?;

    signal.lift_high(
        simd,
        #[inline(always)]
        |s, left, right| (left + right).mul_add_exact(neg_alpha, s),
        #[inline(always)]
        |s, left, right| math::fma_f32_exact(left + right, NEG_ALPHA, s),
    )?;

    Ok(())
}

#[inline(always)]
fn copy_and_scale<S: Simd>(simd: S, src: &[f32], dst: &mut [f32], factor: f32) {
    let factor_simd = f32x8::splat(simd, factor);
    let (src_chunks, src_rest) = src.as_chunks::<SIMD_WIDTH>();
    let (dst_chunks, dst_rest) = dst.as_chunks_mut::<SIMD_WIDTH>();

    for (s, d) in src_chunks.iter().zip(dst_chunks) {
        (f32x8::from_slice(simd, s) * factor_simd).store(d);
    }

    for (&s, d) in src_rest.iter().zip(dst_rest) {
        *d = s * factor;
    }
}

#[inline(always)]
fn lift_samples<S: Simd>(
    simd: S,
    target: &mut [f32],
    left: &[f32],
    right: &[f32],
    f_simd: impl Fn(f32x8<S>, f32x8<S>, f32x8<S>) -> f32x8<S>,
    f_scalar: impl Fn(f32, f32, f32) -> f32,
) {
    let (target_chunks, target_rest) = target.as_chunks_mut::<SIMD_WIDTH>();
    let (left_chunks, left_rest) = left.as_chunks::<SIMD_WIDTH>();
    let (right_chunks, right_rest) = right.as_chunks::<SIMD_WIDTH>();

    for ((t, l), r) in target_chunks.iter_mut().zip(left_chunks).zip(right_chunks) {
        let s = f32x8::from_slice(simd, t);
        let l = f32x8::from_slice(simd, l);
        let r = f32x8::from_slice(simd, r);
        f_simd(s, l, r).store(t);
    }

    for ((t, l), r) in target_rest.iter_mut().zip(left_rest).zip(right_rest) {
        *t = f_scalar(*t, *l, *r);
    }
}

#[inline(always)]
fn scale<S: Simd>(simd: S, samples: &mut [f32], factor: f32) {
    let factor_simd = f32x8::splat(simd, factor);
    let (chunks, rest) = samples.as_chunks_mut::<SIMD_WIDTH>();

    for chunk in chunks {
        (f32x8::from_slice(simd, chunk) * factor_simd).store(chunk);
    }

    for sample in rest {
        *sample *= factor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_strip16_matches_direct_53_and_97() {
        let dims = [
            (16, 16),
            (17, 17),
            (31, 33),
            (32, 32),
            (33, 35),
            (47, 65),
            (64, 128),
        ];
        for (width, height) in dims {
            let input: Vec<f32> = (0..width * height)
                .map(|i| (((i as i32 * 73) % 511) - 255) as f32 * 0.5)
                .collect();

            for transform in [
                WaveletTransform::Reversible53,
                WaveletTransform::Irreversible97,
            ] {
                for low_first in [true, false] {
                    let mut strip_out = input.clone();
                    let mut direct_out = input.clone();
                    let mut vstrip_buf = Vec::new();
                    let cancel = Cancel(None);

                    dispatch!(Level::new(), simd => {
                        filter_vertical_strip(
                            simd,
                            &mut strip_out,
                            width,
                            height,
                            low_first,
                            transform,
                            &mut vstrip_buf,
                            cancel,
                        )
                        .unwrap();
                        filter_vertical_direct(
                            simd,
                            &mut direct_out,
                            width,
                            height,
                            low_first,
                            transform,
                            cancel,
                        )
                        .unwrap();
                    });

                    for i in 0..input.len() {
                        assert_eq!(
                            strip_out[i].to_bits(),
                            direct_out[i].to_bits(),
                            "vertical strip mismatch at {i} for {width}x{height} {transform:?} low_first={low_first}: strip={} vs direct={}",
                            strip_out[i],
                            direct_out[i]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn horizontal_fused_scale_matches_unfused_97() {
        let cancel = Cancel(None);
        for width in [1_usize, 2, 3, 7, 8, 9, 15, 16, 17, 33, 64] {
            for low_first in [true, false] {
                let (num_low, num_high) = if low_first {
                    (width.div_ceil(2), width / 2)
                } else {
                    (width / 2, width.div_ceil(2))
                };
                let low_band: Vec<f32> = (0..num_low).map(|i| (i as f32 * 3.25) - 10.0).collect();
                let high_band: Vec<f32> = (0..num_high).map(|i| (i as f32 * -2.75) + 5.0).collect();

                let mut fused_row = vec![0.0_f32; width];
                let mut unfused_row = vec![0.0_f32; width];
                let mut low_buf_a = vec![0.0_f32; num_low + 2];
                let mut high_buf_a = vec![0.0_f32; num_high + 2];
                let mut low_buf_b = vec![0.0_f32; num_low + 2];
                let mut high_buf_b = vec![0.0_f32; num_high + 2];

                dispatch!(Level::new(), simd => {
                    let mut f_fused = HorizontalFilter {
                        transform: WaveletTransform::Irreversible97,
                        low_first,
                        num_low,
                        num_high,
                        low: &mut low_buf_a,
                        high: &mut high_buf_a,
                    };
                    f_fused
                        .filter_rows(
                            simd,
                            &low_band,
                            &high_band,
                            core::iter::once(fused_row.as_mut_slice()),
                            cancel,
                        )
                        .unwrap();

                    let mut f_unfused = HorizontalFilter {
                        transform: WaveletTransform::Irreversible97,
                        low_first,
                        num_low,
                        num_high,
                        low: &mut low_buf_b,
                        high: &mut high_buf_b,
                    };
                    f_unfused.low[1..=num_low].copy_from_slice(&low_band);
                    f_unfused.high[1..=num_high].copy_from_slice(&high_band);
                    filter_1d(simd, WaveletTransform::Irreversible97, &mut f_unfused).unwrap();
                    let lo = &f_unfused.low[1..=num_low];
                    let hi = &f_unfused.high[1..=num_high];
                    if low_first {
                        interleave_row(simd, lo, hi, &mut unfused_row);
                    } else {
                        interleave_row(simd, hi, lo, &mut unfused_row);
                    }
                });

                for i in 0..width {
                    assert_eq!(
                        fused_row[i].to_bits(),
                        unfused_row[i].to_bits(),
                        "horizontal mismatch at {i} for width={width} low_first={low_first}"
                    );
                }
            }
        }
    }
}
