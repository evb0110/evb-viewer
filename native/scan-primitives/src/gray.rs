use crate::parallel::prelude::*;
use std::{borrow::Cow, ops::Range};

const HISTOGRAM_PARALLEL_PIXELS: usize = 65_536;

fn histogram_strip(strip: &[u8], width: usize, stride: usize) -> [u64; 256] {
    let mut h0 = [0u64; 256];
    let mut h1 = [0u64; 256];
    let mut h2 = [0u64; 256];
    let mut h3 = [0u64; 256];
    for row_with_pad in strip.chunks_exact(stride) {
        let row = &row_with_pad[..width];
        let mut chunks = row.chunks_exact(8);
        for chunk in &mut chunks {
            let i0 = usize::from(chunk[0]);
            let i1 = usize::from(chunk[1]);
            let i2 = usize::from(chunk[2]);
            let i3 = usize::from(chunk[3]);
            h0[i0] = h0[i0].wrapping_add(1);
            h1[i1] = h1[i1].wrapping_add(1);
            h2[i2] = h2[i2].wrapping_add(1);
            h3[i3] = h3[i3].wrapping_add(1);
            let i4 = usize::from(chunk[4]);
            let i5 = usize::from(chunk[5]);
            let i6 = usize::from(chunk[6]);
            let i7 = usize::from(chunk[7]);
            h0[i4] = h0[i4].wrapping_add(1);
            h1[i5] = h1[i5].wrapping_add(1);
            h2[i6] = h2[i6].wrapping_add(1);
            h3[i7] = h3[i7].wrapping_add(1);
        }
        for &value in chunks.remainder() {
            let idx = usize::from(value);
            h0[idx] = h0[idx].wrapping_add(1);
        }
    }
    for i in 0..256 {
        h0[i] = h0[i]
            .wrapping_add(h1[i])
            .wrapping_add(h2[i])
            .wrapping_add(h3[i]);
    }
    h0
}

/// Owned 8-bit grayscale image with an explicit byte stride.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrayImage {
    width: usize,
    height: usize,
    stride: usize,
    data: Vec<u8>,
}

/// Borrowed 8-bit grayscale image with an explicit byte stride.
#[derive(Clone, Copy, Debug)]
pub struct GrayView<'a> {
    width: usize,
    height: usize,
    stride: usize,
    data: &'a [u8],
}

impl GrayImage {
    /// Creates a tightly packed image filled with `value`.
    pub fn new(width: usize, height: usize, value: u8) -> Self {
        Self::with_stride(width, height, width, value)
    }

    /// Creates an image with caller-selected stride.
    pub fn with_stride(width: usize, height: usize, stride: usize, value: u8) -> Self {
        assert!(stride >= width);
        Self {
            width,
            height,
            stride,
            data: vec![value; stride.saturating_mul(height)],
        }
    }

    /// Constructs an image after validating the buffer dimensions.
    pub fn from_vec(width: usize, height: usize, stride: usize, data: Vec<u8>) -> Option<Self> {
        (stride >= width && data.len() == stride.checked_mul(height)?).then_some(Self {
            width,
            height,
            stride,
            data,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub fn stride(&self) -> usize {
        self.stride
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
    pub fn view(&self) -> GrayView<'_> {
        GrayView {
            width: self.width,
            height: self.height,
            stride: self.stride,
            data: &self.data,
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.stride + x]
    }
    pub fn set(&mut self, x: usize, y: usize, value: u8) {
        self.data[y * self.stride + x] = value;
    }

    pub fn row(&self, y: usize) -> &[u8] {
        &self.data[self.row_range(y)]
    }

    pub fn row_mut(&mut self, y: usize) -> &mut [u8] {
        let range = self.row_range(y);
        &mut self.data[range]
    }

    /// 256-bin histogram over visible pixels (ignoring stride padding), unrolled
    /// four ways to break store-to-load forwarding stalls on uniform paper runs.
    pub(crate) fn histogram(&self) -> [u64; 256] {
        if self.width == 0 || self.height == 0 {
            return [0u64; 256];
        }
        if crate::parallel::current_num_threads() <= 1
            || self.width.saturating_mul(self.height) < HISTOGRAM_PARALLEL_PIXELS
        {
            return histogram_strip(&self.data, self.width, self.stride);
        }
        let strip_rows = (16_384 / self.width).clamp(64, 4096).min(self.height);
        let strip_bytes = strip_rows * self.stride;
        self.data
            .par_chunks(strip_bytes)
            .map(|strip| histogram_strip(strip, self.width, self.stride))
            .reduce(
                || [0u64; 256],
                |mut left, right| {
                    for i in 0..256 {
                        left[i] += right[i];
                    }
                    left
                },
            )
    }

    fn row_range(&self, y: usize) -> Range<usize> {
        let start = y * self.stride;
        start..start + self.width
    }

    /// Downscales with area averaging so neither dimension exceeds its bound.
    pub fn downscale_to_fit(&self, max_width: usize, max_height: usize) -> Self {
        if self.width <= max_width && self.height <= max_height {
            return self.clone();
        }
        let scale = (self.width as f64 / max_width.max(1) as f64)
            .max(self.height as f64 / max_height.max(1) as f64);
        let scaled_dimension = |length: usize| ((length as f64 / scale).round() as usize).max(1);
        let out_width = scaled_dimension(self.width);
        let out_height = scaled_dimension(self.height);
        self.downscale_to_dimensions(out_width, out_height)
    }

    /// Downscales with area averaging to the exact requested dimensions.
    pub fn downscale_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        assert!(out_width > 0);
        assert!(out_height > 0);
        if self.width == out_width && self.height == out_height {
            return self.clone();
        }
        let x_taps = AreaTaps::new(self.width, out_width);
        let y_taps = AreaTaps::new(self.height, out_height);
        let area = self.width as u64 * self.height as u64;
        let mut output = Self::new(out_width, out_height, 255);
        output
            .data_mut()
            .par_chunks_mut(out_width)
            .enumerate()
            .for_each_init(
                || vec![0u64; self.width],
                |columns, (oy, output_row)| {
                    columns.fill(0);
                    accumulate_rows(columns, y_taps.get(oy), |y| self.row(y));
                    for (ox, target) in output_row.iter_mut().enumerate() {
                        *target = (weighted_sum(columns, x_taps.get(ox), 1, 0) / area) as u8;
                    }
                },
            );
        output
    }

    /// Resamples to the exact requested dimensions in either direction: area
    /// averaging where the image shrinks, bilinear interpolation where it
    /// grows, so a page scaled up to a document-wide canvas keeps continuous
    /// tone instead of gaining nearest-neighbour blocks.
    pub fn resample_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        assert!(out_width > 0);
        assert!(out_height > 0);
        if self.width == out_width && self.height == out_height {
            return self.clone();
        }
        if out_width <= self.width && out_height <= self.height {
            return self.downscale_to_dimensions(out_width, out_height);
        }
        // Each axis is resampled by the rule that fits its own direction, so a
        // page that grows in one axis and shrinks in the other is neither
        // aliased nor blocked.
        let intermediate = if out_width < self.width {
            Cow::Owned(self.downscale_to_dimensions(out_width, self.height))
        } else if out_height < self.height {
            Cow::Owned(self.downscale_to_dimensions(self.width, out_height))
        } else {
            Cow::Borrowed(self)
        };
        let x_map = axis_samples(intermediate.width, out_width);
        let y_map = axis_samples(intermediate.height, out_height);
        let mut output = Self::new(out_width, out_height, 255);
        output
            .data_mut()
            .par_chunks_mut(out_width)
            .enumerate()
            .for_each(|(oy, row)| {
                let (y0, y1, wy) = y_map[oy];
                let top = intermediate.row(y0);
                let bottom = intermediate.row(y1);
                for (target, &(x0, x1, wx)) in row.iter_mut().zip(&x_map) {
                    let top_value = f64::from(top[x0]) * (1.0 - wx) + f64::from(top[x1]) * wx;
                    let bottom_value =
                        f64::from(bottom[x0]) * (1.0 - wx) + f64::from(bottom[x1]) * wx;
                    *target = (top_value * (1.0 - wy) + bottom_value * wy)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            });
        output
    }
}

/// Flattened exact area-coverage weights for reducing `source_len` samples to
/// `out_len`: the first source index each output covers and the overlap of
/// every covered source sample, in units of 1/`out_len`. Each output's
/// weights sum to `source_len`, so a fractional edge pixel counts only for
/// the share it covers and the same physical cells give the same average at
/// any whole-number resolution multiple.
pub(crate) struct AreaTaps {
    spans: Vec<(usize, usize, usize)>,
    weights: Vec<u64>,
}

impl AreaTaps {
    pub(crate) fn new(source_len: usize, out_len: usize) -> Self {
        let (source, out) = (source_len as u64, out_len as u64);
        let mut spans = Vec::with_capacity(out_len);
        let mut weights = Vec::with_capacity(source_len.saturating_add(out_len));
        for index in 0..out {
            let (low, high) = (index * source, (index + 1) * source);
            let (first, last) = (low / out, (high - 1) / out);
            let start = weights.len();
            for cell in first..=last {
                weights.push(((cell + 1) * out).min(high) - (cell * out).max(low));
            }
            spans.push((first as usize, start, weights.len()));
        }
        Self { spans, weights }
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> (usize, &[u64]) {
        let (first, start, end) = self.spans[index];
        (first, &self.weights[start..end])
    }
}

/// Adds each covered row, scaled by its vertical weight, into `columns`.
pub(crate) fn accumulate_rows<'a>(
    columns: &mut [u64],
    (first, weights): (usize, &[u64]),
    row: impl Fn(usize) -> &'a [u8],
) {
    for (offset, &weight) in weights.iter().enumerate() {
        for (sum, &value) in columns.iter_mut().zip(row(first + offset)) {
            *sum += weight * u64::from(value);
        }
    }
}

/// Weighted horizontal sum of one channel of interleaved column sums.
pub(crate) fn weighted_sum(
    columns: &[u64],
    (first, weights): (usize, &[u64]),
    channels: usize,
    channel: usize,
) -> u64 {
    weights
        .iter()
        .enumerate()
        .map(|(offset, &weight)| weight * columns[(first + offset) * channels + channel])
        .sum()
}

pub(crate) fn axis_samples(source_len: usize, out_len: usize) -> Vec<(usize, usize, f64)> {
    (0..out_len)
        .map(|index| {
            if source_len == 1 || out_len == 1 {
                return (0, 0, 0.0);
            }
            let position = (index as f64 + 0.5) * source_len as f64 / out_len as f64 - 0.5;
            let clamped = position.clamp(0.0, (source_len - 1) as f64);
            let low = clamped.floor() as usize;
            let high = (low + 1).min(source_len - 1);
            (low, high, clamped - low as f64)
        })
        .collect()
}

impl<'a> GrayView<'a> {
    pub fn width(self) -> usize {
        self.width
    }
    pub fn height(self) -> usize {
        self.height
    }
    pub fn stride(self) -> usize {
        self.stride
    }
    #[inline]
    pub fn get(self, x: usize, y: usize) -> u8 {
        self.data[y * self.stride + x]
    }
    pub fn row(self, y: usize) -> &'a [u8] {
        let start = y * self.stride;
        &self.data[start..start + self.width]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_downscale(image: &GrayImage, max_width: usize, max_height: usize) -> GrayImage {
        if image.width <= max_width && image.height <= max_height {
            return image.clone();
        }
        let scale = (image.width as f64 / max_width.max(1) as f64)
            .max(image.height as f64 / max_height.max(1) as f64);
        let out_width = ((image.width as f64 / scale).round() as usize).max(1);
        let out_height = ((image.height as f64 / scale).round() as usize).max(1);
        // Brute-force exact coverage: integrate every source pixel's overlap
        // with each output cell on a grid scaled by both lengths.
        let overlap = |cell: usize, source: usize, source_len: usize, out_len: usize| {
            let (low, high) = (cell * source_len, (cell + 1) * source_len);
            ((source + 1) * out_len)
                .min(high)
                .saturating_sub((source * out_len).max(low)) as u64
        };
        let mut output = GrayImage::new(out_width, out_height, 255);
        for oy in 0..out_height {
            for ox in 0..out_width {
                let mut sum = 0u64;
                for y in 0..image.height {
                    let weight_y = overlap(oy, y, image.height, out_height);
                    for x in 0..image.width {
                        sum += weight_y
                            * overlap(ox, x, image.width, out_width)
                            * u64::from(image.get(x, y));
                    }
                }
                output.set(ox, oy, (sum / (image.width * image.height) as u64) as u8);
            }
        }
        output
    }

    #[test]
    fn preserves_padding_and_averages_pixels() {
        let image = GrayImage::from_vec(2, 2, 3, vec![0, 10, 99, 20, 30, 99]).unwrap();
        assert_eq!(image.view().row(1), &[20, 30]);
        assert_eq!(image.downscale_to_fit(1, 1).get(0, 0), 15);
    }

    #[test]
    fn fractional_horizontal_reduction_integrates_partial_pixel_coverage() {
        let source = GrayImage::from_vec(3, 1, 3, vec![0, 255, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(2, 1).data(),
            &[85, 255],
            "the first output cell covers one black pixel and half a white pixel"
        );
    }

    #[test]
    fn fractional_vertical_reduction_preserves_symmetric_tones() {
        let source = GrayImage::from_vec(1, 3, 1, vec![255, 0, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(1, 2).data(),
            &[170, 170],
            "equal fractional coverage must preserve the symmetry of a white-black-white column"
        );
    }

    #[test]
    fn upscaling_keeps_ink_where_the_page_scale_puts_it() {
        // A bar across the middle fifth of a small page: scaling the page to
        // twice its size has to put the bar across the middle fifth of the
        // result, and interpolate its interior rather than repeat pixels.
        let mut image = GrayImage::new(20, 20, 255);
        for y in 8..12 {
            for x in 2..18 {
                image.set(x, y, 0);
            }
        }

        let scaled = image.resample_to_dimensions(40, 40);

        assert_eq!((scaled.width(), scaled.height()), (40, 40));
        let ink_rows = (0..scaled.height())
            .filter(|&y| (0..scaled.width()).any(|x| scaled.get(x, y) < 128))
            .collect::<Vec<_>>();
        assert_eq!(*ink_rows.first().unwrap(), 16);
        assert_eq!(*ink_rows.last().unwrap(), 23);
        assert_eq!(scaled.get(20, 20), 0);
        assert_eq!(scaled.get(1, 1), 255);
        // A downscale still averages, and a mixed direction does both.
        assert_eq!(image.resample_to_dimensions(10, 10).width(), 10);
        let mixed = image.resample_to_dimensions(40, 10);
        assert_eq!((mixed.width(), mixed.height()), (40, 10));
    }

    #[test]
    fn exact_dimension_downscale_honors_independently_rounded_non_integer_ratio() {
        let image = GrayImage::new(1_000, 1_001, 127);
        let output = image.downscale_to_dimensions(667, 667);

        assert_eq!((output.width(), output.height()), (667, 667));
    }

    #[test]
    fn row_slice_downscale_is_bit_identical_to_scalar_access() {
        let mut state = 0x5036_435f_4752_4159_u64;
        for case in 0..120 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let width = 1 + state as usize % 79;
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let height = 1 + state as usize % 61;
            let stride = width + case % 7;
            let mut image = GrayImage::with_stride(width, height, stride, 231);
            for y in 0..height {
                for value in image.row_mut(y) {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    *value = state as u8;
                }
            }
            let max_width = case % 37;
            let max_height = (case * 11) % 31;
            assert_eq!(
                image.downscale_to_fit(max_width, max_height),
                reference_downscale(&image, max_width, max_height)
            );
        }
    }

    #[test]
    fn histogram_ignores_stride_padding_and_matches_scalar_count() {
        for (width, height, stride_pad) in [
            (0, 0, 0),
            (1, 1, 3),
            (3, 5, 2),
            (17, 9, 5),
            (32, 4, 0),
            (256, 256, 0),
            (301, 260, 7),
            (1, 70_000, 3),
        ] {
            let mut image = GrayImage::with_stride(width, height, width + stride_pad, 255);
            let mut expected = [0u64; 256];
            for y in 0..height {
                for x in 0..width {
                    let v = ((x * 37 + y * 53) & 0xff) as u8;
                    image.set(x, y, v);
                    expected[usize::from(v)] += 1;
                }
            }
            assert_eq!(image.histogram(), expected, "{width}x{height}+{stride_pad}");
        }
    }
}
