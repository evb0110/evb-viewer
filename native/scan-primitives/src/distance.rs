use crate::parallel::prelude::*;
use crate::BinaryImage;
use std::collections::VecDeque;

pub(crate) const INF: i64 = i64::MAX / 8;
const PARALLEL_PIXELS: usize = 65_536;
const PARALLEL_BAND_ROWS: usize = 64;

/// Exact squared Euclidean distance to the nearest black pixel.
///
/// The vertical pass keeps unsquared column distances in the narrowest
/// unsigned lane that can index every row (`u16` up to 65,535 rows), and
/// only for one band of rows at a time. A per-band summary of each column's
/// first and last black row carries seeds across bands, so no full-page
/// vertical plane or transpose is allocated. Each row then runs the exact
/// `i64` Felzenszwalb-Huttenlocher lower envelope.
pub fn squared_euclidean_distance(image: &BinaryImage) -> Vec<u32> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let parallel = width.saturating_mul(height) >= PARALLEL_PIXELS;
    let band_rows = if parallel { PARALLEL_BAND_ROWS } else { height };
    squared_euclidean_distance_banded(image, band_rows, parallel)
}

fn squared_euclidean_distance_banded(
    image: &BinaryImage,
    band_rows: usize,
    parallel: bool,
) -> Vec<u32> {
    if image.height() == 1 {
        return single_row_transform(image);
    }
    // A lane can hold every row index and distance below `height`, with its
    // maximum left free as the "no seed" sentinel.
    if u16::try_from(image.height()).is_ok() {
        banded_transform::<u16>(image, band_rows, parallel)
    } else if u32::try_from(image.height()).is_ok() {
        banded_transform::<u32>(image, band_rows, parallel)
    } else {
        banded_transform::<usize>(image, band_rows, parallel)
    }
}

fn single_row_transform(image: &BinaryImage) -> Vec<u32> {
    let width = image.width();
    let mut values = vec![INF; width];
    for_each_black(image, 0, |x| values[x] = 0);
    let mut transform = TransformScratch::new(width);
    transform_1d(&values, &mut transform);
    transform
        .output
        .into_iter()
        .map(|distance| distance.min(u32::MAX as i64) as u32)
        .collect()
}

/// Unsigned storage for row indices and unsquared vertical distances.
trait Lane: Copy + Ord + Send + Sync {
    const ZERO: Self;
    const NONE: Self;
    fn from_index(index: usize) -> Self;
    fn index(self) -> usize;
    fn saturating_inc_slice(values: &mut [Self]);
    fn min_slice_in_place(dst: &mut [Self], src: &[Self]);
}

impl Lane for u16 {
    const ZERO: Self = 0;
    const NONE: Self = u16::MAX;
    #[inline]
    fn from_index(index: usize) -> Self {
        index as u16
    }
    #[inline]
    fn index(self) -> usize {
        self as usize
    }
    #[inline]
    fn saturating_inc_slice(values: &mut [Self]) {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{u16x8_add_sat, u16x8_splat, v128, v128_load, v128_store};
            let len = values.len();
            let ptr = values.as_mut_ptr();
            let ones = u16x8_splat(1);
            let mut i = 0usize;
            // SAFETY: every `i + 32 <= len` / `i + 8 <= len` stays within `values`
            // (each `v128` holds 8 `u16` lanes).
            unsafe {
                while i + 32 <= len {
                    for off in [0usize, 8, 16, 24] {
                        let p = ptr.add(i + off).cast::<v128>();
                        v128_store(p, u16x8_add_sat(v128_load(p), ones));
                    }
                    i += 32;
                }
                while i + 8 <= len {
                    let p = ptr.add(i).cast::<v128>();
                    v128_store(p, u16x8_add_sat(v128_load(p), ones));
                    i += 8;
                }
            }
            for v in &mut values[i..] {
                *v = v.saturating_add(1);
            }
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        {
            use core::arch::aarch64::{vdupq_n_u16, vld1q_u16, vqaddq_u16, vst1q_u16};
            let len = values.len();
            let ptr = values.as_mut_ptr();
            let mut i = 0usize;
            // SAFETY: every `i + 32 <= len` / `i + 8 <= len` stays within `values`.
            unsafe {
                let ones = vdupq_n_u16(1);
                while i + 32 <= len {
                    for off in [0usize, 8, 16, 24] {
                        let p = ptr.add(i.wrapping_add(off));
                        vst1q_u16(p, vqaddq_u16(vld1q_u16(p), ones));
                    }
                    i = i.wrapping_add(32);
                }
                while i + 8 <= len {
                    let p = ptr.add(i);
                    vst1q_u16(p, vqaddq_u16(vld1q_u16(p), ones));
                    i = i.wrapping_add(8);
                }
            }
            for v in &mut values[i..] {
                *v = v.saturating_add(1);
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            let mut i = 0usize;
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 availability was just checked.
                unsafe {
                    i = saturating_inc_u16_avx2(values);
                }
            }
            for v in &mut values[i..] {
                *v = v.saturating_add(1);
            }
        }
        #[cfg(not(any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )))]
        for v in values {
            *v = v.saturating_add(1);
        }
    }
    #[inline]
    fn min_slice_in_place(dst: &mut [Self], src: &[Self]) {
        assert_eq!(dst.len(), src.len());
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{u16x8_min, v128, v128_load, v128_store};
            let len = dst.len();
            let d_ptr = dst.as_mut_ptr();
            let s_ptr = src.as_ptr();
            let mut i = 0usize;
            // SAFETY: `dst.len() == src.len() == len`; every `i + 32 <= len` /
            // `i + 8 <= len` stays within both slices.
            unsafe {
                while i + 32 <= len {
                    for off in [0usize, 8, 16, 24] {
                        let dp = d_ptr.add(i + off).cast::<v128>();
                        let sp = s_ptr.add(i + off).cast::<v128>();
                        v128_store(dp, u16x8_min(v128_load(dp), v128_load(sp)));
                    }
                    i += 32;
                }
                while i + 8 <= len {
                    let dp = d_ptr.add(i).cast::<v128>();
                    let sp = s_ptr.add(i).cast::<v128>();
                    v128_store(dp, u16x8_min(v128_load(dp), v128_load(sp)));
                    i += 8;
                }
            }
            for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
                *d = (*d).min(s);
            }
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        {
            use core::arch::aarch64::{vld1q_u16, vminq_u16, vst1q_u16};
            let len = dst.len();
            let d_ptr = dst.as_mut_ptr();
            let s_ptr = src.as_ptr();
            let mut i = 0usize;
            // SAFETY: `dst.len() == src.len() == len`; every `i + 32 <= len` /
            // `i + 8 <= len` stays within both slices.
            unsafe {
                while i + 32 <= len {
                    for off in [0usize, 8, 16, 24] {
                        let dp = d_ptr.add(i.wrapping_add(off));
                        let sp = s_ptr.add(i.wrapping_add(off));
                        vst1q_u16(dp, vminq_u16(vld1q_u16(dp), vld1q_u16(sp)));
                    }
                    i = i.wrapping_add(32);
                }
                while i + 8 <= len {
                    let dp = d_ptr.add(i);
                    let sp = s_ptr.add(i);
                    vst1q_u16(dp, vminq_u16(vld1q_u16(dp), vld1q_u16(sp)));
                    i = i.wrapping_add(8);
                }
            }
            for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
                *d = (*d).min(s);
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            let mut i = 0usize;
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 availability was just checked.
                unsafe {
                    i = min_slice_u16_avx2(dst, src);
                }
            }
            for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
                *d = (*d).min(s);
            }
        }
        #[cfg(not(any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        )))]
        for (d, &s) in dst.iter_mut().zip(src) {
            *d = (*d).min(s);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn saturating_inc_u16_avx2(values: &mut [u16]) -> usize {
    use core::arch::x86_64::{
        __m256i, _mm256_adds_epu16, _mm256_loadu_si256, _mm256_set1_epi16, _mm256_storeu_si256,
    };
    let len = values.len();
    let ptr = values.as_mut_ptr();
    let ones = _mm256_set1_epi16(1);
    let mut i = 0usize;
    while i + 64 <= len {
        for off in [0usize, 16, 32, 48] {
            let p = ptr.add(i.wrapping_add(off)).cast::<__m256i>();
            _mm256_storeu_si256(p, _mm256_adds_epu16(_mm256_loadu_si256(p), ones));
        }
        i = i.wrapping_add(64);
    }
    while i + 16 <= len {
        let p = ptr.add(i).cast::<__m256i>();
        _mm256_storeu_si256(p, _mm256_adds_epu16(_mm256_loadu_si256(p), ones));
        i = i.wrapping_add(16);
    }
    i
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn min_slice_u16_avx2(dst: &mut [u16], src: &[u16]) -> usize {
    use core::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_min_epu16, _mm256_storeu_si256};
    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let mut i = 0usize;
    while i + 64 <= len {
        for off in [0usize, 16, 32, 48] {
            let dp = d_ptr.add(i.wrapping_add(off)).cast::<__m256i>();
            let sp = s_ptr.add(i.wrapping_add(off)).cast::<__m256i>();
            _mm256_storeu_si256(
                dp,
                _mm256_min_epu16(_mm256_loadu_si256(dp), _mm256_loadu_si256(sp)),
            );
        }
        i = i.wrapping_add(64);
    }
    while i + 16 <= len {
        let dp = d_ptr.add(i).cast::<__m256i>();
        let sp = s_ptr.add(i).cast::<__m256i>();
        _mm256_storeu_si256(
            dp,
            _mm256_min_epu16(_mm256_loadu_si256(dp), _mm256_loadu_si256(sp)),
        );
        i = i.wrapping_add(16);
    }
    i
}

macro_rules! lane_scalar {
    ($($lane:ty),*) => {$(
        impl Lane for $lane {
            const ZERO: Self = 0;
            const NONE: Self = <$lane>::MAX;
            #[inline]
            fn from_index(index: usize) -> Self {
                index as $lane
            }
            #[inline]
            fn index(self) -> usize {
                self as usize
            }
            #[inline]
            fn saturating_inc_slice(values: &mut [Self]) {
                for v in values {
                    *v = v.saturating_add(1);
                }
            }
            #[inline]
            fn min_slice_in_place(dst: &mut [Self], src: &[Self]) {
                for (d, &s) in dst.iter_mut().zip(src) {
                    *d = (*d).min(s);
                }
            }
        }
    )*};
}
lane_scalar!(u32, usize);

fn banded_transform<T: Lane>(image: &BinaryImage, band_rows: usize, parallel: bool) -> Vec<u32> {
    let width = image.width();
    let height = image.height();
    let band_rows = band_rows.clamp(1, height);
    let (above, below) = band_seed_carries::<T>(image, band_rows, parallel);
    let mut output = vec![u32::MAX; width * height];
    let band = |scratch: &mut BandScratch<T>, (band, rows): (usize, &mut [u32])| {
        let carries = band * width..(band + 1) * width;
        transform_band(
            image,
            band * band_rows,
            rows,
            &above[carries.clone()],
            &below[carries],
            scratch,
        );
    };
    let band_len = width * band_rows;
    if parallel {
        output
            .par_chunks_mut(band_len)
            .enumerate()
            .for_each_init(|| BandScratch::new(width, band_rows), band);
    } else {
        let mut scratch = BandScratch::new(width, band_rows);
        output
            .chunks_mut(band_len)
            .enumerate()
            .for_each(|item| band(&mut scratch, item));
    }
    output
}

/// Returns, for every band and column, the nearest black row strictly above
/// and strictly below the band.
fn band_seed_carries<T: Lane>(
    image: &BinaryImage,
    band_rows: usize,
    parallel: bool,
) -> (Vec<T>, Vec<T>) {
    let width = image.width();
    let height = image.height();
    let bands = height.div_ceil(band_rows);
    let mut first = vec![T::NONE; bands * width];
    let mut last = vec![T::NONE; bands * width];
    if bands == 1 {
        return (first, last);
    }
    let summarize = |(band, (first, last)): (usize, (&mut [T], &mut [T]))| {
        for y in band * band_rows..((band + 1) * band_rows).min(height) {
            for_each_black(image, y, |x| {
                if first[x] == T::NONE {
                    first[x] = T::from_index(y);
                }
                last[x] = T::from_index(y);
            });
        }
    };
    if parallel {
        first
            .par_chunks_mut(width)
            .zip(last.par_chunks_mut(width))
            .enumerate()
            .for_each(summarize);
    } else {
        first
            .chunks_mut(width)
            .zip(last.chunks_mut(width))
            .enumerate()
            .for_each(summarize);
    }
    // Turn per-band extremes into carries in place: a band's `above` is the
    // last seed of the nearest earlier band that has one, and symmetrically
    // for `below`.
    let mut running = vec![T::NONE; width];
    for band in last.chunks_mut(width) {
        for (carry, seed) in band.iter_mut().zip(&mut running) {
            let band_last = *carry;
            *carry = *seed;
            if band_last != T::NONE {
                *seed = band_last;
            }
        }
    }
    running.fill(T::NONE);
    for band in first.chunks_mut(width).rev() {
        for (carry, seed) in band.iter_mut().zip(&mut running) {
            let band_first = *carry;
            *carry = *seed;
            if band_first != T::NONE {
                *seed = band_first;
            }
        }
    }
    (last, first)
}

fn for_each_black(image: &BinaryImage, y: usize, mut visit: impl FnMut(usize)) {
    let words_per_line = image.words_per_line();
    let row = &image.words()[y * words_per_line..(y + 1) * words_per_line];
    for (word_index, &word) in row.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let offset = bits.leading_zeros() as usize;
            let x = word_index * 32 + offset;
            if x < image.width() {
                visit(x);
            }
            bits &= !(1u32 << (31 - offset));
        }
    }
}

struct BandScratch<T> {
    vertical: Vec<T>,
    nearest: Vec<T>,
    values: Vec<i64>,
    transform: TransformScratch,
}

impl<T: Lane> BandScratch<T> {
    fn new(width: usize, band_rows: usize) -> Self {
        Self {
            vertical: vec![T::NONE; width * band_rows],
            nearest: vec![T::NONE; width],
            values: vec![INF; width],
            transform: TransformScratch::new(width),
        }
    }
}

fn transform_band<T: Lane>(
    image: &BinaryImage,
    first_y: usize,
    output: &mut [u32],
    above: &[T],
    below: &[T],
    scratch: &mut BandScratch<T>,
) {
    let width = image.width();
    let rows = output.len() / width;
    let end_y = first_y + rows;
    let vertical = &mut scratch.vertical[..rows * width];
    for (dist, &seed) in scratch.nearest.iter_mut().zip(above) {
        *dist = if seed == T::NONE {
            T::NONE
        } else {
            T::from_index(first_y - 1 - seed.index())
        };
    }
    for (local_y, row) in vertical.chunks_mut(width).enumerate() {
        T::saturating_inc_slice(&mut scratch.nearest);
        for_each_black(image, first_y + local_y, |x| scratch.nearest[x] = T::ZERO);
        row.copy_from_slice(&scratch.nearest);
    }
    for (dist, &seed) in scratch.nearest.iter_mut().zip(below) {
        *dist = if seed == T::NONE {
            T::NONE
        } else {
            T::from_index(seed.index() - end_y)
        };
    }
    for (local_y, row) in vertical.chunks_mut(width).enumerate().rev() {
        T::saturating_inc_slice(&mut scratch.nearest);
        for_each_black(image, first_y + local_y, |x| scratch.nearest[x] = T::ZERO);
        T::min_slice_in_place(row, &scratch.nearest);
    }
    for (row, output_row) in vertical.chunks(width).zip(output.chunks_mut(width)) {
        if row.iter().all(|&distance| distance == T::ZERO) {
            output_row.fill(0);
            continue;
        }
        for (value, &distance) in scratch.values.iter_mut().zip(row) {
            *value = if distance == T::NONE {
                INF
            } else {
                square(distance.index())
            };
        }
        transform_1d(&scratch.values, &mut scratch.transform);
        for (target, &distance) in output_row.iter_mut().zip(&scratch.transform.output) {
            *target = distance.min(u32::MAX as i64) as u32;
        }
    }
}

/// Finds positive 3x3 local maxima in a squared-distance field.
///
/// Flat maxima are collapsed to one deterministic representative per
/// 4-connected plateau. Infinite values are not peaks.
pub fn find_peaks(distances: &[u32], width: usize, height: usize) -> Vec<(usize, usize)> {
    assert_eq!(distances.len(), width.saturating_mul(height));
    if width == 0 || height == 0 {
        return Vec::new();
    }

    let mut maxima = BinaryImage::new(width, height);
    let words_per_line = maxima.words_per_line();
    let strip_words = PARALLEL_BAND_ROWS * words_per_line;
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
    let scan_strip = |(strip_index, strip_slice): (usize, &mut [u32])| {
        let strip_start_y = strip_index * PARALLEL_BAND_ROWS;
        for (local_y, row_words) in strip_slice.chunks_exact_mut(words_per_line).enumerate() {
            let y = strip_start_y + local_y;
            let prev = (y > 0).then(|| &distances[(y - 1) * width..y * width]);
            let curr = &distances[y * width..(y + 1) * width];
            let next = (y + 1 < height).then(|| &distances[(y + 1) * width..(y + 2) * width]);
            if let (Some(prev), Some(next)) = (prev, next) {
                if width >= 3 {
                    if is_border_maximum(Some(prev), curr, Some(next), 0, width) {
                        row_words[0] |= 1u32 << 31;
                    }
                    let end_x = width - 1;
                    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
                    let mut x = scan_peaks_interior_neon(prev, curr, next, row_words, end_x);
                    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                    let mut x = 1usize;
                    #[cfg(target_arch = "x86_64")]
                    if use_avx2 {
                        // SAFETY: AVX2 availability was checked before entering `scan_strip`.
                        unsafe {
                            x = scan_peaks_interior_avx2(prev, curr, next, row_words, end_x);
                        }
                    }
                    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
                    while x + 4 <= end_x {
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        let all_zero = unsafe {
                            use core::arch::wasm32::{v128, v128_any_true, v128_load};
                            !v128_any_true(v128_load(curr.as_ptr().add(x).cast::<v128>()))
                        };
                        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                        let all_zero = (curr[x] | curr[x + 1] | curr[x + 2] | curr[x + 3]) == 0;
                        if all_zero {
                            x = x.wrapping_add(4);
                            continue;
                        }
                        for ix in x..x + 4 {
                            let value = curr[ix];
                            if value != 0
                                && value != u32::MAX
                                && curr[ix - 1] <= value
                                && curr[ix + 1] <= value
                                && prev[ix - 1] <= value
                                && prev[ix] <= value
                                && prev[ix + 1] <= value
                                && next[ix - 1] <= value
                                && next[ix] <= value
                                && next[ix + 1] <= value
                            {
                                row_words[ix >> 5] |= 1u32 << (31 - (ix & 31));
                            }
                        }
                        x = x.wrapping_add(4);
                    }
                    while x < end_x {
                        let value = curr[x];
                        if value != 0
                            && value != u32::MAX
                            && curr[x - 1] <= value
                            && curr[x + 1] <= value
                            && prev[x - 1] <= value
                            && prev[x] <= value
                            && prev[x + 1] <= value
                            && next[x - 1] <= value
                            && next[x] <= value
                            && next[x + 1] <= value
                        {
                            row_words[x >> 5] |= 1u32 << (31 - (x & 31));
                        }
                        x = x.wrapping_add(1);
                    }
                    let last_x = width - 1;
                    if is_border_maximum(Some(prev), curr, Some(next), last_x, width) {
                        row_words[last_x >> 5] |= 1u32 << (31 - (last_x & 31));
                    }
                    continue;
                }
            }
            for x in 0..width {
                if is_border_maximum(prev, curr, next, x, width) {
                    row_words[x >> 5] |= 1u32 << (31 - (x & 31));
                }
            }
        }
    };

    if width.saturating_mul(height) >= PARALLEL_PIXELS && crate::parallel::current_num_threads() > 1
    {
        maxima
            .words_mut()
            .par_chunks_mut(strip_words)
            .enumerate()
            .for_each(scan_strip);
    } else {
        maxima
            .words_mut()
            .chunks_mut(strip_words)
            .enumerate()
            .for_each(scan_strip);
    }

    extract_peaks_from_maxima(&maxima, distances, width, height)
}

pub(crate) fn extract_peaks_from_maxima(
    maxima: &BinaryImage,
    distances: &[u32],
    width: usize,
    height: usize,
) -> Vec<(usize, usize)> {
    if maxima.words().iter().all(|&word| word == 0) {
        return Vec::new();
    }

    let words_per_line = maxima.words_per_line();
    let mut visited = BinaryImage::new(width, height);
    let mut peaks = Vec::new();
    let mut queue = VecDeque::new();
    for (y, row_words) in maxima.words().chunks_exact(words_per_line).enumerate() {
        for (word_index, &word_value) in row_words.iter().enumerate() {
            let mut word = word_value;
            while word != 0 {
                let bit = word.leading_zeros() as usize;
                word &= !(1u32 << (31 - bit));
                let x = (word_index << 5) + bit;
                if visited.get(x, y) {
                    continue;
                }
                let value = distances[y * width + x];
                visited.set(x, y, true);
                queue.push_back((x, y));
                let mut representative = (x, y);
                while let Some((current_x, current_y)) = queue.pop_front() {
                    representative = representative.min((current_x, current_y));
                    for (neighbor_x, neighbor_y) in neighbors4(current_x, current_y, width, height)
                    {
                        if maxima.get(neighbor_x, neighbor_y)
                            && !visited.get(neighbor_x, neighbor_y)
                            && distances[neighbor_y * width + neighbor_x] == value
                        {
                            visited.set(neighbor_x, neighbor_y, true);
                            queue.push_back((neighbor_x, neighbor_y));
                        }
                    }
                }
                peaks.push(representative);
            }
        }
    }
    peaks
}

#[inline]
pub(crate) fn is_border_maximum(
    prev: Option<&[u32]>,
    curr: &[u32],
    next: Option<&[u32]>,
    x: usize,
    width: usize,
) -> bool {
    let value = curr[x];
    if value == 0 || value == u32::MAX {
        return false;
    }
    let left = x > 0;
    let right = x + 1 < width;
    if (left && curr[x - 1] > value) || (right && curr[x + 1] > value) {
        return false;
    }
    if let Some(row) = prev {
        if row[x] > value || (left && row[x - 1] > value) || (right && row[x + 1] > value) {
            return false;
        }
    }
    if let Some(row) = next {
        if row[x] > value || (left && row[x - 1] > value) || (right && row[x + 1] > value) {
            return false;
        }
    }
    true
}

fn neighbors4(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let mut neighbors = [(0, 0); 4];
    let mut count = 0;
    if x > 0 {
        neighbors[count] = (x - 1, y);
        count += 1;
    }
    if x + 1 < width {
        neighbors[count] = (x + 1, y);
        count += 1;
    }
    if y > 0 {
        neighbors[count] = (x, y - 1);
        count += 1;
    }
    if y + 1 < height {
        neighbors[count] = (x, y + 1);
        count += 1;
    }
    neighbors.into_iter().take(count)
}

/// Squares an index or distance in `i64`. Squaring in `usize` first would
/// overflow on 32-bit targets once a page is 65,536 pixels long.
fn square(value: usize) -> i64 {
    let value = value as i64;
    value * value
}

#[derive(Clone, Copy, Default)]
struct EnvelopeNode {
    seed: usize,
    term: i64,
    seed_f: f64,
    boundary: f64,
}

pub(crate) struct TransformScratch {
    nodes: Vec<EnvelopeNode>,
    pub(crate) output: Vec<i64>,
}

impl TransformScratch {
    pub(crate) fn new(len: usize) -> Self {
        Self {
            nodes: vec![EnvelopeNode::default(); len.saturating_add(1)],
            output: vec![0; len],
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn scan_peaks_interior_neon(
    prev: &[u32],
    curr: &[u32],
    next: &[u32],
    row_words: &mut [u32],
    end_x: usize,
) -> usize {
    use core::arch::aarch64::{
        vbicq_u32, vceqq_u32, vcgeq_u32, vdupq_n_u32, vld1q_u32, vmaxq_u32, vmaxvq_u32, vst1q_u32,
    };
    let pp = prev.as_ptr();
    let cp = curr.as_ptr();
    let np = next.as_ptr();
    let mut x = 1usize;
    // SAFETY: `1 <= x` and `x + 4 <= end_x == width - 1`, so `x - 1..x + 5`
    // stays strictly within `prev`, `curr`, and `next` (all length `width`).
    unsafe {
        let zero = vdupq_n_u32(0);
        let max_u32 = vdupq_n_u32(u32::MAX);
        while x + 4 <= end_x {
            let v = vld1q_u32(cp.add(x));
            if vmaxvq_u32(v) == 0 {
                x = x.wrapping_add(4);
                continue;
            }
            let m0 = vmaxq_u32(vld1q_u32(cp.add(x - 1)), vld1q_u32(cp.add(x + 1)));
            let m1 = vmaxq_u32(vld1q_u32(pp.add(x - 1)), vld1q_u32(pp.add(x)));
            let m2 = vmaxq_u32(vld1q_u32(pp.add(x + 1)), vld1q_u32(np.add(x - 1)));
            let m3 = vmaxq_u32(vld1q_u32(np.add(x)), vld1q_u32(np.add(x + 1)));
            let max_nbr = vmaxq_u32(vmaxq_u32(m0, m1), vmaxq_u32(m2, m3));
            let ok = vbicq_u32(
                vbicq_u32(vcgeq_u32(v, max_nbr), vceqq_u32(v, zero)),
                vceqq_u32(v, max_u32),
            );
            if vmaxvq_u32(ok) != 0 {
                let mut lanes = [0u32; 4];
                vst1q_u32(lanes.as_mut_ptr(), ok);
                for (k, &lane) in lanes.iter().enumerate() {
                    if lane != 0 {
                        let ix = x.wrapping_add(k);
                        row_words[ix >> 5] |= 1u32 << (31 - (ix & 31));
                    }
                }
            }
            x = x.wrapping_add(4);
        }
    }
    x
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_peaks_interior_avx2(
    prev: &[u32],
    curr: &[u32],
    next: &[u32],
    row_words: &mut [u32],
    end_x: usize,
) -> usize {
    use core::arch::x86_64::{
        __m256i, _mm256_andnot_si256, _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256,
        _mm256_max_epu32, _mm256_movemask_ps, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_setzero_si256, _mm256_testz_si256,
    };
    let pp = prev.as_ptr();
    let cp = curr.as_ptr();
    let np = next.as_ptr();
    let zero = _mm256_setzero_si256();
    let all_ones = _mm256_set1_epi32(-1);
    let mut x = 1usize;
    while x + 8 <= end_x {
        let v = _mm256_loadu_si256(cp.add(x).cast::<__m256i>());
        if _mm256_testz_si256(v, v) != 0 {
            x = x.wrapping_add(8);
            continue;
        }
        let m0 = _mm256_max_epu32(
            _mm256_loadu_si256(cp.add(x - 1).cast::<__m256i>()),
            _mm256_loadu_si256(cp.add(x + 1).cast::<__m256i>()),
        );
        let m1 = _mm256_max_epu32(
            _mm256_loadu_si256(pp.add(x - 1).cast::<__m256i>()),
            _mm256_loadu_si256(pp.add(x).cast::<__m256i>()),
        );
        let m2 = _mm256_max_epu32(
            _mm256_loadu_si256(pp.add(x + 1).cast::<__m256i>()),
            _mm256_loadu_si256(np.add(x - 1).cast::<__m256i>()),
        );
        let m3 = _mm256_max_epu32(
            _mm256_loadu_si256(np.add(x).cast::<__m256i>()),
            _mm256_loadu_si256(np.add(x + 1).cast::<__m256i>()),
        );
        let max_nbr = _mm256_max_epu32(_mm256_max_epu32(m0, m1), _mm256_max_epu32(m2, m3));
        let ge = _mm256_cmpeq_epi32(_mm256_max_epu32(v, max_nbr), v);
        let bad = _mm256_or_si256(_mm256_cmpeq_epi32(v, zero), _mm256_cmpeq_epi32(v, all_ones));
        let ok = _mm256_andnot_si256(bad, ge);
        let mut mask = _mm256_movemask_ps(_mm256_castsi256_ps(ok)) as u32;
        while mask != 0 {
            let k = mask.trailing_zeros() as usize;
            mask &= mask.wrapping_sub(1);
            let ix = x.wrapping_add(k);
            row_words[ix >> 5] |= 1u32 << (31 - (ix & 31));
        }
        x = x.wrapping_add(8);
    }
    x
}

pub(crate) fn transform_1d(values: &[i64], scratch: &mut TransformScratch) {
    let n = values.len();
    let needed = n.saturating_add(1);
    if scratch.nodes.len() < needed {
        scratch.nodes.resize(needed, EnvelopeNode::default());
    }
    scratch.output.resize(n, 0);
    let mut top = 0usize;
    let mut has_seed = false;
    let mut prev_seed = 0usize;
    let mut prev_term = 0i64;
    let mut prev_f = 0.0f64;
    let mut prev_boundary = f64::NEG_INFINITY;
    let nodes = &mut scratch.nodes[..needed];
    for (seed, &seed_val) in values.iter().enumerate() {
        if seed_val >= INF {
            continue;
        }
        let seed_sq = (seed as i64).wrapping_mul(seed as i64);
        let seed_term = seed_val.wrapping_add(seed_sq);
        let seed_f = seed as f64;
        if !has_seed {
            nodes[0] = EnvelopeNode {
                seed,
                term: seed_term,
                seed_f,
                boundary: f64::NEG_INFINITY,
            };
            prev_seed = seed;
            prev_term = seed_term;
            prev_f = seed_f;
            prev_boundary = f64::NEG_INFINITY;
            has_seed = true;
            continue;
        }
        // Dividing by a power of 2 (`2 * 1`, `2 * 2`, `2 * 4`) is bit-identical
        // in IEEE-754 to multiplying by its exact dyadic reciprocal.
        let mut intersection = {
            let num = seed_term.wrapping_sub(prev_term) as f64;
            match seed.wrapping_sub(prev_seed) {
                1 => num * 0.5,
                2 => num * 0.25,
                4 => num * 0.125,
                _ => num / (2.0 * (seed_f - prev_f)),
            }
        };
        if intersection <= prev_boundary && top > 0 {
            loop {
                top = top.wrapping_sub(1);
                let node = nodes[top];
                let num = seed_term.wrapping_sub(node.term) as f64;
                intersection = match seed.wrapping_sub(node.seed) {
                    1 => num * 0.5,
                    2 => num * 0.25,
                    4 => num * 0.125,
                    _ => num / (2.0 * (seed_f - node.seed_f)),
                };
                if intersection > node.boundary || top == 0 {
                    break;
                }
            }
        }
        top = top.wrapping_add(1);
        nodes[top] = EnvelopeNode {
            seed,
            term: seed_term,
            seed_f,
            boundary: intersection,
        };
        prev_seed = seed;
        prev_term = seed_term;
        prev_f = seed_f;
        prev_boundary = intersection;
    }
    if !has_seed {
        scratch.output.fill(INF);
        return;
    }
    nodes[top.wrapping_add(1)].boundary = f64::INFINITY;
    let output = scratch.output.as_mut_slice();
    let last_f = (n.saturating_sub(1)) as f64;
    let mut candidate = 0usize;
    let mut x = 0usize;
    while x < n {
        let mut next_b = nodes[candidate.wrapping_add(1)].boundary;
        let xf = x as f64;
        while next_b < xf {
            candidate = candidate.wrapping_add(1);
            next_b = nodes[candidate.wrapping_add(1)].boundary;
        }
        let end_x = if next_b >= last_f {
            n
        } else {
            (next_b.floor() as usize).wrapping_add(1).min(n)
        };
        let seed = nodes[candidate].seed;
        let seed_i64 = seed as i64;
        let seed_val = values[seed];
        let mut d = (x as i64).wrapping_sub(seed_i64);
        if end_x == x.wrapping_add(1) {
            output[x] = d.wrapping_mul(d).wrapping_add(seed_val);
        } else {
            for target in &mut output[x..end_x] {
                *target = d.wrapping_mul(d).wrapping_add(seed_val);
                d = d.wrapping_add(1);
            }
        }
        x = end_x;
    }
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
fn reference_transform_1d(values: &[i64]) -> Vec<i64> {
    let seeds: Vec<usize> = values
        .iter()
        .enumerate()
        .filter_map(|(index, &value)| (value < INF).then_some(index))
        .collect();
    if seeds.is_empty() {
        return vec![INF; values.len()];
    }
    let mut envelope = vec![0usize; seeds.len()];
    let mut boundaries = vec![f64::NEG_INFINITY; seeds.len() + 1];
    let mut top = 0usize;
    envelope[0] = seeds[0];
    boundaries[1] = f64::INFINITY;
    for &seed in &seeds[1..] {
        let mut intersection;
        loop {
            let previous = envelope[top];
            intersection = ((values[seed] + square(seed)) - (values[previous] + square(previous)))
                as f64
                / (2.0 * (seed as f64 - previous as f64));
            if intersection > boundaries[top] || top == 0 {
                break;
            }
            top -= 1;
        }
        top += 1;
        envelope[top] = seed;
        boundaries[top] = intersection;
        boundaries[top + 1] = f64::INFINITY;
    }
    let mut output = vec![0; values.len()];
    let mut candidate = 0usize;
    for (x, target) in output.iter_mut().enumerate() {
        while boundaries[candidate + 1] < x as f64 {
            candidate += 1;
        }
        let seed = envelope[candidate];
        let d = x.abs_diff(seed) as i64;
        *target = d * d + values[seed];
    }
    output
}

/// The previous implementation: a full-page `i64` vertical plane of
/// squared column distances followed by the row envelope.
#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
fn reference_squared_euclidean_distance(image: &BinaryImage) -> Vec<u32> {
    let width = image.width();
    let height = image.height();
    let mut vertical = vec![INF; width * height];
    for x in 0..width {
        let mut last = None;
        for y in 0..height {
            if image.get(x, y) {
                last = Some(y);
                vertical[y * width + x] = 0;
            } else if let Some(seed) = last {
                let d = y - seed;
                vertical[y * width + x] = square(d);
            }
        }
        last = None;
        for y in (0..height).rev() {
            if image.get(x, y) {
                last = Some(y);
            } else if let Some(seed) = last {
                let d = seed - y;
                vertical[y * width + x] = vertical[y * width + x].min(square(d));
            }
        }
    }
    let mut output = vec![u32::MAX; width * height];
    for y in 0..height {
        let row = &vertical[y * width..(y + 1) * width];
        let transformed = reference_transform_1d(row);
        for (target, distance) in output[y * width..(y + 1) * width]
            .iter_mut()
            .zip(transformed)
        {
            *target = distance.min(u32::MAX as i64) as u32;
        }
    }
    output
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
pub(crate) fn verify_simd_oracle() -> Result<(), (usize, usize)> {
    fn check_case(
        case_id: usize,
        image: &BinaryImage,
        band_rows: usize,
        expected: &[u32],
    ) -> Result<(), (usize, usize)> {
        let actual = banded_transform::<u16>(image, band_rows, false);
        if actual.len() != expected.len() {
            return Err((case_id, 0));
        }
        if let Some(index) = actual
            .iter()
            .zip(expected)
            .position(|(actual_value, expected_value)| actual_value != expected_value)
        {
            return Err((case_id, index));
        }
        Ok(())
    }

    // Case 1: 8x3 image with a single black pixel at (0, 0) and one band of 3 rows.
    // Width 8 forces the u16x8 SIMD loop; pixel index 8 at (0, 1) is the first
    // affected pixel for a vertical-increment mutant, while unseeded columns stay
    // saturated and the reverse pass folds against the forward pass.
    let mut witness = BinaryImage::new(8, 3);
    witness.set(0, 0, true);
    let witness_expected = reference_squared_euclidean_distance(&witness);
    check_case(1, &witness, 3, &witness_expected)?;

    let mut case_id = 1usize;
    let mut state = 0x4449_5354_5349_4d44_u64;
    for (width, height) in [(7, 13), (8, 17), (15, 25), (31, 19), (32, 23), (65, 31)] {
        let mut image = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                if (state >> 58) == 0 {
                    image.set(x, y, true);
                }
            }
        }
        let expected = reference_squared_euclidean_distance(&image);
        for band_rows in [1, 4, 7, height] {
            case_id += 1;
            check_case(case_id, &image, band_rows, &expected)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_transform_scratch_is_bit_identical_to_allocating_reference() {
        let mut state = 0x4544_545f_5034_4153_u64;
        let mut scratch = TransformScratch::new(97);
        for case in 0..200 {
            let len = 1 + case % 97;
            let mut values = vec![INF; len];
            for (index, value) in values.iter_mut().enumerate() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                if state >> 61 != 0 || index == case % len {
                    *value = ((state >> 32) % 10_000) as i64;
                }
            }
            transform_1d(&values, &mut scratch);
            assert_eq!(scratch.output, reference_transform_1d(&values));
        }
    }

    #[test]
    fn matches_brute_force_for_deterministic_small_patterns() {
        for salt in 0..13 {
            let mut image = BinaryImage::new(9, 7);
            for y in 0usize..7 {
                for x in 0usize..9 {
                    image.set(x, y, (x * 17 + y * 11 + salt) % 19 == 0);
                }
            }
            image.set(salt % 9, salt % 7, true);
            let actual = squared_euclidean_distance(&image);
            for y in 0usize..7 {
                for x in 0usize..9 {
                    let expected = (0..7)
                        .flat_map(|sy| (0..9).map(move |sx| (sx, sy)))
                        .filter(|&(sx, sy)| image.get(sx, sy))
                        .map(|(sx, sy)| {
                            let dx = x.abs_diff(sx);
                            let dy = y.abs_diff(sy);
                            (dx * dx + dy * dy) as u32
                        })
                        .min()
                        .unwrap();
                    assert_eq!(actual[y * 9 + x], expected);
                }
            }
        }
    }

    fn random_binary(
        width: usize,
        height: usize,
        density_shift: u32,
        state: &mut u64,
    ) -> BinaryImage {
        let mut image = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                image.set(x, y, *state >> (64 - density_shift) == 0);
            }
        }
        image
    }

    fn assert_all_lanes_match_reference(image: &BinaryImage) {
        let expected = reference_squared_euclidean_distance(image);
        assert_eq!(squared_euclidean_distance(image), expected);
        if image.width() == 0 || image.height() == 0 {
            return;
        }
        for band_rows in [1, 3, 64, image.height()] {
            for parallel in [false, true] {
                if u16::try_from(image.height()).is_ok() {
                    assert_eq!(
                        banded_transform::<u16>(image, band_rows, parallel),
                        expected
                    );
                }
                assert_eq!(
                    banded_transform::<u32>(image, band_rows, parallel),
                    expected
                );
                assert_eq!(
                    banded_transform::<usize>(image, band_rows, parallel),
                    expected
                );
            }
        }
    }

    #[test]
    fn banded_lanes_are_bit_exact_to_the_full_plane_reference() {
        let mut state = 0x5045_4454_5f4d_3350_u64;
        for (width, height, density_shift) in [
            (1, 1, 1),
            (9, 7, 3),
            (33, 65, 4),
            (31, 129, 7),
            (257, 257, 4),
            (255, 257, 9),
            (300, 300, 14),
        ] {
            let image = random_binary(width, height, density_shift, &mut state);
            assert_all_lanes_match_reference(&image);
        }
    }

    #[test]
    fn distance_edge_cases_match_the_reference() {
        for (width, height) in [(0, 0), (0, 5), (5, 0)] {
            assert!(squared_euclidean_distance(&BinaryImage::new(width, height)).is_empty());
        }
        let mut single = BinaryImage::new(1, 1);
        assert_eq!(squared_euclidean_distance(&single), vec![u32::MAX]);
        single.set(0, 0, true);
        assert_eq!(squared_euclidean_distance(&single), vec![0]);

        for (width, height) in [(1, 1), (17, 5), (300, 300)] {
            let white = BinaryImage::new(width, height);
            assert_all_lanes_match_reference(&white);
            assert!(squared_euclidean_distance(&white)
                .iter()
                .all(|&distance| distance == u32::MAX));
            let black = white.invert();
            assert_all_lanes_match_reference(&black);
            assert!(squared_euclidean_distance(&black)
                .iter()
                .all(|&distance| distance == 0));
        }

        // A lone seed in one column leaves other columns to the horizontal
        // envelope, and a wide row exercises the parallel row path.
        let mut wide = BinaryImage::new(70_001, 1);
        wide.set(35_000, 0, true);
        assert_all_lanes_match_reference(&wide);
        let mut lone = BinaryImage::new(300, 300);
        lone.set(299, 0, true);
        assert_all_lanes_match_reference(&lone);
    }

    #[test]
    fn tall_columns_cross_the_u16_lane_limit_exactly() {
        // 65,535 rows is the tallest page a `u16` lane holds; one more row
        // falls back to `u32`. Both distances must reach the far end exactly.
        for height in [usize::from(u16::MAX), usize::from(u16::MAX) + 1] {
            let mut image = BinaryImage::new(2, height);
            image.set(0, 0, true);
            image.set(1, height / 2, true);
            let expected = reference_squared_euclidean_distance(&image);
            let actual = squared_euclidean_distance(&image);
            assert_eq!(actual, expected, "height {height}");
            // The bottom of column 0 is nearest to column 1's midpoint seed.
            let rise = (height - 1 - height / 2) as u64;
            assert_eq!(u64::from(actual[(height - 1) * 2]), 1 + rise * rise);
            // Column 1's top pixel is nearest to column 0's top seed.
            assert_eq!(actual[1], 1);
            for band_rows in [64, 4_099] {
                assert_eq!(banded_transform::<u32>(&image, band_rows, true), expected);
            }
        }
    }

    #[test]
    fn distances_past_65_535_pixels_square_in_64_bits() {
        // A 32-bit `usize` overflows on 65,536 squared; the transform must
        // widen before squaring in both the vertical and horizontal pass.
        let mut column = BinaryImage::new(1, 65_537);
        column.set(0, 0, true);
        let distances = squared_euclidean_distance(&column);
        for (y, &distance) in distances.iter().enumerate() {
            let expected = (y as u64 * y as u64).min(u64::from(u32::MAX));
            assert_eq!(u64::from(distance), expected, "row {y}");
        }
        assert_eq!(distances[65_535], 65_535 * 65_535);
        assert_eq!(distances[65_536], u32::MAX);

        let mut row = BinaryImage::new(65_537, 1);
        row.set(0, 0, true);
        row.set(65_536, 0, true);
        let distances = squared_euclidean_distance(&row);
        for (x, &distance) in distances.iter().enumerate() {
            let nearest = x.min(65_536 - x) as u64;
            assert_eq!(u64::from(distance), nearest * nearest, "column {x}");
        }
        assert_eq!(distances[32_768], 1 << 30);
    }

    #[test]
    fn peak_finder_collapses_four_connected_plateaus() {
        let distances = [
            0, 0, 0, 0, 0, //
            0, 4, 4, 0, 3, //
            0, 4, 4, 0, 0, //
            0, 0, 0, 0, 0,
        ];
        assert_eq!(find_peaks(&distances, 5, 4), vec![(1, 1), (4, 1)]);
    }

    #[test]
    fn edge_pixels_can_be_peaks_but_lose_to_a_higher_neighbor() {
        assert_eq!(find_peaks(&[1], 1, 1), [(0, 0)]);
        assert_eq!(find_peaks(&[1, 2], 2, 1), [(1, 0)]);
        assert_eq!(find_peaks(&[1, 2], 1, 2), [(0, 1)]);
        assert_eq!(find_peaks(&[0, 0, 0, 2, 0, 1], 3, 2), [(0, 1), (2, 1)]);
    }

    #[test]
    fn a_higher_diagonal_suppresses_but_an_equal_diagonal_does_not_join() {
        assert_eq!(find_peaks(&[1, 0, 0, 0, 2, 0, 0, 0, 0], 3, 3), [(1, 1)]);
        assert_eq!(find_peaks(&[0, 1, 1, 0, 0, 0], 2, 3), [(1, 0), (0, 1)]);
    }

    #[test]
    fn plateaus_can_extend_left_and_back_up_from_the_first_visited_pixel() {
        assert_eq!(find_peaks(&[0, 1, 0, 1, 1, 0], 3, 2), [(0, 1)]);
        assert_eq!(find_peaks(&[1, 0, 1, 1, 1, 1, 0, 0, 0], 3, 3), [(0, 0)]);
    }

    #[test]
    fn a_seed_at_the_start_of_a_single_axis_gives_exact_squared_distances() {
        for (width, height, far_edge) in [(3, 1, (2, 0)), (1, 3, (0, 2))] {
            let mut image = BinaryImage::new(width, height);
            image.set(0, 0, true);
            let distances = squared_euclidean_distance(&image);
            assert_eq!(distances, [0, 1, 4]);
            assert_eq!(find_peaks(&distances, width, height), [far_edge]);
        }
    }

    #[test]
    fn banded_u16_vertical_pass_matches_reference_across_simd_widths() {
        assert_eq!(verify_simd_oracle(), Ok(()));
    }

    #[test]
    fn find_peaks_matches_reference_across_plateaus_borders_and_parallel_strips() {
        fn reference_find_peaks(
            distances: &[u32],
            width: usize,
            height: usize,
        ) -> Vec<(usize, usize)> {
            let mut maxima = vec![false; distances.len()];
            for y in 0..height {
                for x in 0..width {
                    let index = y * width + x;
                    let value = distances[index];
                    if value == 0 || value == u32::MAX {
                        continue;
                    }
                    maxima[index] =
                        (y.saturating_sub(1)..=(y + 1).min(height - 1)).all(|neighbor_y| {
                            (x.saturating_sub(1)..=(x + 1).min(width - 1)).all(|neighbor_x| {
                                distances[neighbor_y * width + neighbor_x] <= value
                            })
                        });
                }
            }
            let mut visited = vec![false; distances.len()];
            let mut peaks = Vec::new();
            let mut queue = VecDeque::new();
            for y in 0..height {
                for x in 0..width {
                    let index = y * width + x;
                    if !maxima[index] || visited[index] {
                        continue;
                    }
                    let value = distances[index];
                    visited[index] = true;
                    queue.push_back((x, y));
                    let mut representative = (x, y);
                    while let Some((cx, cy)) = queue.pop_front() {
                        representative = representative.min((cx, cy));
                        for (nx, ny) in neighbors4(cx, cy, width, height) {
                            let ni = ny * width + nx;
                            if maxima[ni] && !visited[ni] && distances[ni] == value {
                                visited[ni] = true;
                                queue.push_back((nx, ny));
                            }
                        }
                    }
                    peaks.push(representative);
                }
            }
            peaks
        }

        // Empty and degenerate shapes.
        for (width, height) in [(0, 0), (0, 5), (5, 0), (1, 1), (1, 7), (7, 1), (2, 2)] {
            let values = vec![3u32; width * height];
            assert_eq!(
                find_peaks(&values, width, height),
                reference_find_peaks(&values, width, height),
                "constant {width}x{height}"
            );
            let zeros = vec![0u32; width * height];
            assert!(find_peaks(&zeros, width, height).is_empty());
            let infs = vec![u32::MAX; width * height];
            assert!(find_peaks(&infs, width, height).is_empty());
        }

        // Deterministic randomized fields with borders, zeros, u32::MAX, and small plateaus.
        let mut state = 0x5045_414b_535f_3233_u64;
        for (width, height) in [(1, 19), (19, 1), (2, 13), (13, 2), (33, 27), (67, 71)] {
            let mut field = vec![0u32; width * height];
            for value in &mut field {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                *value = match (state >> 56) % 10 {
                    0 => 0,
                    9 => u32::MAX,
                    n => n as u32,
                };
            }
            assert_eq!(
                find_peaks(&field, width, height),
                reference_find_peaks(&field, width, height),
                "random {width}x{height}"
            );
        }

        // Parallel-threshold field (>= 65_536 pixels) spanning multiple 64-row strips
        // with plateaus crossing strip boundaries (row 63-64 and row 127-128) and borders.
        let (width, height) = (301, 260);
        let binary = random_binary(width, height, 7, &mut state);
        let mut distances = squared_euclidean_distance(&binary);
        // Carve a U-shaped plateau crossing the 64-row strip boundary at y = 63..=65
        // whose leftmost pixel is below its topmost pixel, and a border plateau.
        for (x, y) in [
            (100, 62),
            (100, 63),
            (100, 64),
            (99, 64),
            (98, 64),
            (98, 63),
            (0, 127),
            (0, 128),
            (1, 128),
            (300, 258),
            (300, 259),
        ] {
            distances[y * width + x] = 50_000;
        }
        assert_eq!(
            find_peaks(&distances, width, height),
            reference_find_peaks(&distances, width, height)
        );
    }
}
