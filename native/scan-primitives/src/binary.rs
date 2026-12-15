use crate::parallel::prelude::*;

const PARALLEL_PIXELS: usize = 65_536;

/// Bit-packed binary image. Black pixels are one; words are MSB-first. Padding bits are zero.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BinaryImage {
    width: usize,
    height: usize,
    words_per_line: usize,
    words: Vec<u32>,
}

impl BinaryImage {
    /// Creates a white image. Each scanline is padded independently to a 32-bit word.
    pub fn new(width: usize, height: usize) -> Self {
        let words_per_line = width.div_ceil(32);
        Self {
            width,
            height,
            words_per_line,
            words: vec![0; words_per_line.saturating_mul(height)],
        }
    }

    /// Builds independent packed scanlines in parallel. Raster transforms use
    /// this instead of synchronizing one bit mutation at a time over large
    /// source pages.
    pub fn from_fn_parallel(
        width: usize,
        height: usize,
        predicate: impl Fn(usize, usize) -> bool + Sync,
    ) -> Self {
        let mut output = Self::new(width, height);
        if width == 0 || height == 0 {
            return output;
        }
        let words_per_line = output.words_per_line;
        output
            .words
            .par_chunks_mut(words_per_line)
            .enumerate()
            .for_each(|(y, row)| {
                for (word_x, target) in row.iter_mut().enumerate() {
                    let first_x = word_x * 32;
                    let mut word = 0u32;
                    for bit in 0..32 {
                        let x = first_x + bit;
                        if x < width && predicate(x, y) {
                            word |= 1 << (31 - bit);
                        }
                    }
                    *target = word;
                }
            });
        output
    }

    /// Builds a binary image by filling each row's packed MSB-first `u32` words.
    /// Unused trailing padding bits in the final word of each row are masked to zero.
    pub fn from_row_words(
        width: usize,
        height: usize,
        mut fill_row: impl FnMut(usize, &mut [u32]),
    ) -> Self {
        let mut output = Self::new(width, height);
        if width == 0 || height == 0 {
            return output;
        }
        let wpl = output.words_per_line;
        let rem = width % 32;
        let last_mask = if rem == 0 {
            u32::MAX
        } else {
            u32::MAX << (32 - rem)
        };
        for y in 0..height {
            let row = &mut output.words[y * wpl..(y + 1) * wpl];
            fill_row(y, row);
            row[wpl - 1] &= last_mask;
        }
        output
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub fn words_per_line(&self) -> usize {
        self.words_per_line
    }
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    pub(crate) fn words_mut(&mut self) -> &mut [u32] {
        &mut self.words
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        let word = self.words[y * self.words_per_line + x / 32];
        word & (1 << (31 - x % 32)) != 0
    }

    pub fn set(&mut self, x: usize, y: usize, black: bool) {
        let index = y * self.words_per_line + x / 32;
        let mask = 1 << (31 - x % 32);
        if black {
            self.words[index] |= mask;
        } else {
            self.words[index] &= !mask;
        }
    }

    pub fn count_black(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }

    /// Tight inclusive `(left, top, right, bottom)` bounding box of all black pixels,
    /// computed via word-packed scans. Returns `None` when the image is all white.
    pub fn black_bounds(&self) -> Option<(usize, usize, usize, usize)> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let wpl = self.words_per_line;
        let words = &self.words;
        let top = (0..self.height).find(|&y| {
            let row = &words[y * wpl..(y + 1) * wpl];
            row.iter().any(|&w| w != 0)
        })?;
        let bottom = (top..self.height)
            .rev()
            .find(|&y| {
                let row = &words[y * wpl..(y + 1) * wpl];
                row.iter().any(|&w| w != 0)
            })
            .expect("top row already has a nonzero word");
        let mut left = self.width;
        let mut right = 0usize;
        for y in top..=bottom {
            let row = &words[y * wpl..(y + 1) * wpl];
            let left_end = if left == self.width {
                wpl
            } else {
                (left / 32 + 1).min(wpl)
            };
            for (wi, &w) in row[..left_end].iter().enumerate() {
                if w != 0 {
                    let cand = wi * 32 + w.leading_zeros() as usize;
                    if cand < left {
                        left = cand;
                    }
                    break;
                }
            }
            let min_right_word = right / 32;
            for wi in (min_right_word..wpl).rev() {
                let w = row[wi];
                if w != 0 {
                    let cand = wi * 32 + 31 - w.trailing_zeros() as usize;
                    if cand > right {
                        right = cand;
                    }
                    break;
                }
            }
        }
        Some((left, top, right, bottom))
    }

    /// Copies all bits of `self` into `dst` at `(left, top)` using word-packed
    /// operations, overwriting the target rectangle `[left..left+w, top..top+h)`.
    pub fn blit_into(&self, dst: &mut Self, left: usize, top: usize) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        assert!(
            left.saturating_add(self.width) <= dst.width
                && top.saturating_add(self.height) <= dst.height,
            "blit_into target rectangle ({left}..{}, {top}..{}) exceeds destination {}x{}",
            left.saturating_add(self.width),
            top.saturating_add(self.height),
            dst.width,
            dst.height
        );
        let src_wpl = self.words_per_line;
        let dst_wpl = dst.words_per_line;
        let shift = left & 31;
        let dst_first_word = left >> 5;
        let right = left + self.width;
        let dst_last_word = (right - 1) >> 5;
        let last_src_bits = self.width & 31;
        let last_src_mask = if last_src_bits == 0 {
            u32::MAX
        } else {
            u32::MAX << (32 - last_src_bits)
        };
        let first_dst_mask = u32::MAX >> shift;
        let end_rem = right & 31;
        let last_dst_mask = if end_rem == 0 {
            u32::MAX
        } else {
            u32::MAX << (32 - end_rem)
        };

        for y in 0..self.height {
            let src_row = &self.words[y * src_wpl..(y + 1) * src_wpl];
            let dst_row = &mut dst.words[(top + y) * dst_wpl..(top + y + 1) * dst_wpl];
            if shift == 0 {
                let full_words = self.width >> 5;
                if full_words > 0 {
                    dst_row[dst_first_word..dst_first_word + full_words]
                        .copy_from_slice(&src_row[..full_words]);
                }
                if last_src_bits != 0 {
                    let target = &mut dst_row[dst_first_word + full_words];
                    *target = (*target & !last_src_mask) | (src_row[full_words] & last_src_mask);
                }
            } else if dst_first_word == dst_last_word {
                let mask = first_dst_mask & last_dst_mask;
                let bits = (src_row[0] >> shift) & mask;
                let target = &mut dst_row[dst_first_word];
                *target = (*target & !mask) | bits;
            } else {
                let inv_shift = 32 - shift;
                // First destination word: preserve high `shift` bits.
                let s0 = src_row[0];
                let d0 = &mut dst_row[dst_first_word];
                *d0 = (*d0 & !first_dst_mask) | (s0 >> shift);
                // Interior destination words: completely overwritten.
                let mut prev = s0;
                for (i, &cur) in src_row.iter().enumerate().take(src_wpl).skip(1) {
                    let dst_wi = dst_first_word + i;
                    if dst_wi < dst_last_word {
                        dst_row[dst_wi] = (prev << inv_shift) | (cur >> shift);
                    } else {
                        let bits = ((prev << inv_shift) | (cur >> shift)) & last_dst_mask;
                        let target = &mut dst_row[dst_last_word];
                        *target = (*target & !last_dst_mask) | bits;
                    }
                    prev = cur;
                }
                // Trailing carry if destination spans one more word than source.
                if dst_first_word + src_wpl == dst_last_word {
                    let bits = (prev << inv_shift) & last_dst_mask;
                    let target = &mut dst_row[dst_last_word];
                    *target = (*target & !last_dst_mask) | bits;
                }
            }
        }
    }

    /// Extracts a `[left..left+width, top..top+height)` sub-rectangle using
    /// word-shifted copies. Pixels outside `self` remain white (`false`).
    pub fn crop_rect(&self, left: usize, top: usize, width: usize, height: usize) -> Self {
        let mut output = Self::new(width, height);
        if width == 0 || height == 0 || left >= self.width || top >= self.height {
            return output;
        }
        let copy_w = width.min(self.width - left);
        let copy_h = height.min(self.height - top);
        let src_wpl = self.words_per_line;
        let dst_wpl = output.words_per_line;
        let shift = left & 31;
        let src_first = left >> 5;
        let full_words = copy_w >> 5;
        let rem_bits = copy_w & 31;
        let rem_mask = if rem_bits == 0 {
            0u32
        } else {
            u32::MAX << (32 - rem_bits)
        };
        for y in 0..copy_h {
            let src_row = &self.words[(top + y) * src_wpl..(top + y + 1) * src_wpl];
            let dst_row = &mut output.words[y * dst_wpl..(y + 1) * dst_wpl];
            if shift == 0 {
                if full_words > 0 {
                    dst_row[..full_words]
                        .copy_from_slice(&src_row[src_first..src_first + full_words]);
                }
                if rem_bits != 0 {
                    dst_row[full_words] = src_row[src_first + full_words] & rem_mask;
                }
            } else {
                let inv_shift = 32 - shift;
                for i in 0..full_words {
                    let s0 = src_row[src_first + i];
                    let s1 = src_row[src_first + i + 1];
                    dst_row[i] = (s0 << shift) | (s1 >> inv_shift);
                }
                if rem_bits != 0 {
                    let s0 = src_row[src_first + full_words];
                    let s1 = src_row
                        .get(src_first + full_words + 1)
                        .copied()
                        .unwrap_or(0);
                    dst_row[full_words] = ((s0 << shift) | (s1 >> inv_shift)) & rem_mask;
                }
            }
        }
        output
    }

    /// Returns the packed MSB-first `u32` words for row `y`.
    #[inline]
    pub fn row_words(&self, y: usize) -> &[u32] {
        let start = y * self.words_per_line;
        &self.words[start..start + self.words_per_line]
    }

    /// Counts black (`true`) pixels on row `y` across `left..=right`.
    #[inline]
    pub fn count_black_in_row_range(&self, y: usize, left: usize, right: usize) -> usize {
        if self.width == 0 || y >= self.height || left > right || left >= self.width {
            return 0;
        }
        let right = right.min(self.width - 1);
        let row = self.row_words(y);
        let w0 = left >> 5;
        let w1 = right >> 5;
        let first_mask = u32::MAX >> (left & 31);
        let last_mask = u32::MAX << (31 - (right & 31));
        if w0 == w1 {
            return (row[w0] & first_mask & last_mask).count_ones() as usize;
        }
        let mut count = (row[w0] & first_mask).count_ones() as usize;
        for &word in &row[w0 + 1..w1] {
            count += word.count_ones() as usize;
        }
        count + (row[w1] & last_mask).count_ones() as usize
    }

    /// Returns `(min_x, max_x, count)` of black pixels on row `y` within `left..=right`.
    #[inline]
    pub fn row_black_bounds_and_count(
        &self,
        y: usize,
        left: usize,
        right: usize,
    ) -> Option<(usize, usize, usize)> {
        if self.width == 0 || y >= self.height || left > right || left >= self.width {
            return None;
        }
        let right = right.min(self.width - 1);
        let row = self.row_words(y);
        let w0 = left >> 5;
        let w1 = right >> 5;
        let first_mask = u32::MAX >> (left & 31);
        let last_mask = u32::MAX << (31 - (right & 31));
        if w0 == w1 {
            let word = row[w0] & first_mask & last_mask;
            if word == 0 {
                return None;
            }
            let min_x = (w0 << 5) + word.leading_zeros() as usize;
            let max_x = (w0 << 5) + 31 - word.trailing_zeros() as usize;
            return Some((min_x, max_x, word.count_ones() as usize));
        }
        let mut min_x = usize::MAX;
        let mut max_x = 0usize;
        let mut count = 0usize;
        let first_word = row[w0] & first_mask;
        if first_word != 0 {
            min_x = (w0 << 5) + first_word.leading_zeros() as usize;
            max_x = (w0 << 5) + 31 - first_word.trailing_zeros() as usize;
            count += first_word.count_ones() as usize;
        }
        for (offset, &word) in row[w0 + 1..w1].iter().enumerate() {
            if word != 0 {
                let wi = w0 + 1 + offset;
                if min_x == usize::MAX {
                    min_x = (wi << 5) + word.leading_zeros() as usize;
                }
                max_x = (wi << 5) + 31 - word.trailing_zeros() as usize;
                count += word.count_ones() as usize;
            }
        }
        let last_word = row[w1] & last_mask;
        if last_word != 0 {
            if min_x == usize::MAX {
                min_x = (w1 << 5) + last_word.leading_zeros() as usize;
            }
            max_x = (w1 << 5) + 31 - last_word.trailing_zeros() as usize;
            count += last_word.count_ones() as usize;
        }
        (count > 0).then_some((min_x, max_x, count))
    }

    /// Sets every pixel in row `y` across `left..=right` to black (`true`).
    #[inline]
    pub fn set_row_range(&mut self, y: usize, left: usize, right: usize) {
        if self.width == 0 || y >= self.height || left > right || left >= self.width {
            return;
        }
        let right = right.min(self.width - 1);
        let wpl = self.words_per_line;
        let row = &mut self.words[y * wpl..(y + 1) * wpl];
        let w0 = left >> 5;
        let w1 = right >> 5;
        let first_mask = u32::MAX >> (left & 31);
        let last_mask = u32::MAX << (31 - (right & 31));
        if w0 == w1 {
            row[w0] |= first_mask & last_mask;
            return;
        }
        row[w0] |= first_mask;
        row[w0 + 1..w1].fill(u32::MAX);
        row[w1] |= last_mask;
    }

    /// ORs bits from `src` row `y` across `left..=right` into `self` row `y`.
    #[inline]
    pub fn or_row_range_from(&mut self, src: &Self, y: usize, left: usize, right: usize) {
        assert_eq!((self.width, self.height), (src.width, src.height));
        if self.width == 0 || y >= self.height || left > right || left >= self.width {
            return;
        }
        let right = right.min(self.width - 1);
        let wpl = self.words_per_line;
        let src_row = &src.words[y * wpl..(y + 1) * wpl];
        let dst_row = &mut self.words[y * wpl..(y + 1) * wpl];
        let w0 = left >> 5;
        let w1 = right >> 5;
        let first_mask = u32::MAX >> (left & 31);
        let last_mask = u32::MAX << (31 - (right & 31));
        if w0 == w1 {
            dst_row[w0] |= src_row[w0] & first_mask & last_mask;
            return;
        }
        dst_row[w0] |= src_row[w0] & first_mask;
        for (dst, &s) in dst_row[w0 + 1..w1].iter_mut().zip(&src_row[w0 + 1..w1]) {
            *dst |= s;
        }
        dst_row[w1] |= src_row[w1] & last_mask;
    }

    /// Retains only pixels lying inside the border frame
    /// `x < left || x + right >= width || y < top || y + bottom >= height`.
    pub fn clip_to_border_bands(
        &self,
        left: usize,
        right: usize,
        top: usize,
        bottom: usize,
    ) -> Self {
        let mut output = Self::new(self.width, self.height);
        if self.width == 0 || self.height == 0 {
            return output;
        }
        if left.saturating_add(right) >= self.width || top.saturating_add(bottom) >= self.height {
            output.words.copy_from_slice(&self.words);
            return output;
        }
        let wpl = self.words_per_line;
        let mid_start = top.min(self.height);
        let mid_end = self.height.saturating_sub(bottom).max(mid_start);
        if mid_start > 0 {
            output.words[..mid_start * wpl].copy_from_slice(&self.words[..mid_start * wpl]);
        }
        if mid_end < self.height {
            output.words[mid_end * wpl..].copy_from_slice(&self.words[mid_end * wpl..]);
        }
        let right_start = self.width.saturating_sub(right);
        for y in mid_start..mid_end {
            if left > 0 {
                output.or_row_range_from(self, y, 0, left - 1);
            }
            if right > 0 {
                output.or_row_range_from(self, y, right_start, self.width - 1);
            }
        }
        output
    }

    pub fn invert(&self) -> Self {
        let words = if self.width.saturating_mul(self.height) >= PARALLEL_PIXELS {
            self.words.par_iter().map(|&word| !word).collect()
        } else {
            self.words.iter().map(|&word| !word).collect()
        };
        let mut output = Self {
            width: self.width,
            height: self.height,
            words_per_line: self.words_per_line,
            words,
        };
        output.clear_padding();
        output
    }

    pub fn and(&self, other: &Self) -> Self {
        self.zip_words(other, |left, right| left & right)
    }

    pub fn or(&self, other: &Self) -> Self {
        self.zip_words(other, |left, right| left | right)
    }

    pub fn subtract(&self, other: &Self) -> Self {
        self.zip_words(other, |left, right| left & !right)
    }

    pub fn into_subtract(mut self, other: &Self) -> Self {
        self.zip_words_in_place(other, |left, right| left & !right);
        self
    }

    fn zip_words(&self, other: &Self, operation: impl Fn(u32, u32) -> u32 + Sync) -> Self {
        assert_eq!((self.width, self.height), (other.width, other.height));
        let words = if self.width.saturating_mul(self.height) >= PARALLEL_PIXELS {
            self.words
                .par_iter()
                .zip(other.words.par_iter())
                .map(|(&left, &right)| operation(left, right))
                .collect()
        } else {
            self.words
                .iter()
                .zip(other.words.iter())
                .map(|(&left, &right)| operation(left, right))
                .collect()
        };
        let mut output = Self {
            width: self.width,
            height: self.height,
            words_per_line: self.words_per_line,
            words,
        };
        output.clear_padding();
        output
    }

    fn zip_words_in_place(&mut self, other: &Self, operation: impl Fn(u32, u32) -> u32 + Sync) {
        assert_eq!((self.width, self.height), (other.width, other.height));
        if self.width.saturating_mul(self.height) >= PARALLEL_PIXELS {
            self.words
                .par_iter_mut()
                .zip(other.words.par_iter())
                .for_each(|(target, right)| *target = operation(*target, *right));
        } else {
            self.words
                .iter_mut()
                .zip(other.words.iter())
                .for_each(|(target, right)| *target = operation(*target, *right));
        }
        self.clear_padding();
    }

    pub(crate) fn clear_padding(&mut self) {
        if self.width == 0 || self.width.is_multiple_of(32) {
            return;
        }
        let mask = u32::MAX << (32 - self.width % 32);
        for y in 0..self.height {
            self.words[(y + 1) * self.words_per_line - 1] &= mask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_msb_first_words_and_zero_padding() {
        let mut image = BinaryImage::new(33, 1);
        image.set(0, 0, true);
        image.set(32, 0, true);
        assert_eq!(image.words(), &[0x8000_0000, 0x8000_0000]);
        assert_eq!(image.invert().words(), &[0x7fff_ffff, 0]);
    }

    #[test]
    fn crop_range_and_border_clip_match_pixel_reference() {
        let mut src = BinaryImage::new(97, 29);
        for y in 0..src.height() {
            for x in 0..src.width() {
                if (x * 7 + y * 13) % 5 == 0 || (x + y) % 11 == 0 {
                    src.set(x, y, true);
                }
            }
        }
        for &(left, top, w, h) in &[
            (0, 0, 97, 29),
            (1, 2, 31, 10),
            (17, 5, 65, 19),
            (32, 3, 64, 20),
            (63, 10, 50, 25),
        ] {
            let got = src.crop_rect(left, top, w, h);
            let mut expected = BinaryImage::new(w, h);
            for y in 0..h.min(src.height().saturating_sub(top)) {
                for x in 0..w.min(src.width().saturating_sub(left)) {
                    expected.set(x, y, src.get(left + x, top + y));
                }
            }
            assert_eq!(got, expected);
        }
        for y in [0, 7, 28] {
            for &(l, r) in &[(0, 0), (5, 19), (0, 31), (17, 65), (31, 96), (64, 96)] {
                let expected_cnt = (l..=r).filter(|&x| src.get(x, y)).count();
                assert_eq!(src.count_black_in_row_range(y, l, r), expected_cnt);
                let mut min_x = usize::MAX;
                let mut max_x = 0usize;
                for x in l..=r {
                    if src.get(x, y) {
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                    }
                }
                let expected_bounds = (expected_cnt > 0).then_some((min_x, max_x, expected_cnt));
                assert_eq!(src.row_black_bounds_and_count(y, l, r), expected_bounds);
            }
        }
        let mut filled = BinaryImage::new(97, 29);
        let mut ored = BinaryImage::new(97, 29);
        for &(y, l, r) in &[
            (0, 3, 27),
            (1, 15, 79),
            (2, 0, 96),
            (3, 32, 63),
            (4, 65, 95),
        ] {
            filled.set_row_range(y, l, r);
            ored.or_row_range_from(&src, y, l, r);
            for x in 0..97 {
                assert_eq!(filled.get(x, y), (l..=r).contains(&x));
                assert_eq!(ored.get(x, y), (l..=r).contains(&x) && src.get(x, y));
            }
        }
        for &(l, r, t, b) in &[(0, 0, 0, 0), (7, 11, 3, 5), (33, 35, 1, 2), (60, 60, 5, 5)] {
            let clipped = src.clip_to_border_bands(l, r, t, b);
            let expected = BinaryImage::from_fn_parallel(src.width(), src.height(), |x, y| {
                src.get(x, y) && (x < l || x + r >= src.width() || y < t || y + b >= src.height())
            });
            assert_eq!(clipped, expected);
        }
    }

    #[test]
    fn bit_operations_match_naive_pixels() {
        let mut a = BinaryImage::new(67, 3);
        let mut b = BinaryImage::new(67, 3);
        for y in 0..3 {
            for x in 0..67 {
                a.set(x, y, (x + y) % 3 == 0);
                b.set(x, y, (x * 2 + y) % 5 == 0);
            }
        }
        for y in 0..3 {
            for x in 0..67 {
                assert_eq!(a.and(&b).get(x, y), a.get(x, y) && b.get(x, y));
                assert_eq!(a.or(&b).get(x, y), a.get(x, y) || b.get(x, y));
                assert_eq!(a.subtract(&b).get(x, y), a.get(x, y) && !b.get(x, y));
            }
        }
        assert_eq!(a.clone().into_subtract(&b), a.subtract(&b));
    }

    #[test]
    fn parallel_builder_matches_individual_bit_writes() {
        let mut expected = BinaryImage::new(67, 43);
        for y in 0..expected.height() {
            for x in 0..expected.width() {
                expected.set(x, y, (x * 7 + y * 13) % 19 < 5);
            }
        }
        let actual = BinaryImage::from_fn_parallel(67, 43, |x, y| (x * 7 + y * 13) % 19 < 5);
        assert_eq!(actual, expected);
    }

    #[test]
    fn black_bounds_matches_pixel_scan() {
        assert_eq!(BinaryImage::new(0, 0).black_bounds(), None);
        assert_eq!(BinaryImage::new(65, 17).black_bounds(), None);
        for &(w, h) in &[(1, 1), (31, 5), (32, 8), (33, 9), (97, 23)] {
            for &(l, t, r, b) in &[
                (0, 0, w - 1, h - 1),
                (w - 1, h - 1, w - 1, h - 1),
                (w / 3, h / 2, (w * 2 / 3).max(w / 3), h - 1),
            ] {
                let mut img = BinaryImage::new(w, h);
                img.set(l, t, true);
                img.set(r, b, true);
                assert_eq!(img.black_bounds(), Some((l, t, r, b)));
            }
        }
    }

    #[test]
    fn blit_into_matches_pixel_copy_across_all_bit_alignments() {
        let mut base = BinaryImage::new(131, 19);
        for y in 0..19 {
            for x in 0..131 {
                base.set(x, y, (x * 5 + y * 3) % 7 < 3);
            }
        }
        for &src_w in &[1, 7, 31, 32, 33, 64, 65, 79] {
            let src = BinaryImage::from_fn_parallel(src_w, 9, |x, y| (x * 11 + y * 17) % 13 < 6);
            for left in [0, 1, 7, 15, 31, 32, 33, 47] {
                if left + src_w > base.width() {
                    continue;
                }
                let mut fast = base.clone();
                src.blit_into(&mut fast, left, 5);
                let mut naive = base.clone();
                for y in 0..src.height() {
                    for x in 0..src.width() {
                        naive.set(left + x, 5 + y, src.get(x, y));
                    }
                }
                assert_eq!(fast, naive, "src_w={src_w} left={left}");
            }
        }
    }
}
