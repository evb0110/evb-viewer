use crate::distance::{
    extract_peaks_from_maxima, is_border_maximum, squared_euclidean_distance, transform_1d,
    TransformScratch,
};
use crate::parallel::prelude::*;
use crate::{BinaryImage, GrayImage};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Component {
    pub label: u32,
    pub area: usize,
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    start: u32,
    end: u32,
    label: u32,
}

#[derive(Clone, Debug)]
pub struct ComponentMap {
    width: usize,
    height: usize,
    row_offsets: Vec<usize>,
    runs: Vec<Run>,
    components: Vec<Component>,
}

/// Compact CSR index mapping each 1-based component label to its horizontal runs
/// `(y, start, end)` in ascending row/column order.
#[derive(Clone, Debug)]
pub struct ComponentRuns {
    offsets: Vec<usize>,
    runs: Vec<(u32, u32, u32)>,
}

impl ComponentRuns {
    /// Returns all horizontal runs `(y, start, end)` belonging to 1-based `label`.
    #[inline]
    pub fn runs_for(&self, label: u32) -> &[(u32, u32, u32)] {
        let idx = label as usize;
        &self.runs[self.offsets[idx]..self.offsets[idx + 1]]
    }
}

impl ComponentMap {
    /// Labels black foreground with 8-connectivity.
    pub fn from_binary(image: &BinaryImage) -> Self {
        let width_u32 =
            u32::try_from(image.width()).expect("component map width exceeds u32 coordinates");
        let height = image.height();
        let wpl = image.words_per_line();
        let all_words = image.words();
        let (mut runs, row_offsets) =
            if height >= 256 && image.width().saturating_mul(height) >= 512_000 {
                const BAND_ROWS: usize = 64;
                let bands: Vec<(Vec<usize>, Vec<Run>)> = (0..height.div_ceil(BAND_ROWS))
                    .into_par_iter()
                    .map(|band| {
                        let y0 = band * BAND_ROWS;
                        let y1 = (y0 + BAND_ROWS).min(height);
                        let mut counts = Vec::with_capacity(y1 - y0);
                        let mut local_runs = Vec::with_capacity((y1 - y0) * 4);
                        for y in y0..y1 {
                            let start = local_runs.len();
                            let ws = y * wpl;
                            extract_row_runs(&all_words[ws..ws + wpl], width_u32, &mut local_runs);
                            counts.push(local_runs.len() - start);
                        }
                        (counts, local_runs)
                    })
                    .collect();
                let total_runs: usize = bands.iter().map(|(_, r)| r.len()).sum();
                let mut runs = Vec::with_capacity(total_runs);
                let mut row_offsets = Vec::with_capacity(height.saturating_add(1));
                row_offsets.push(0);
                let mut offset = 0usize;
                for (counts, local_runs) in bands {
                    for c in counts {
                        offset += c;
                        row_offsets.push(offset);
                    }
                    runs.extend_from_slice(&local_runs);
                }
                (runs, row_offsets)
            } else {
                let mut runs = Vec::with_capacity(height.saturating_mul(4));
                let mut row_offsets = Vec::with_capacity(height.saturating_add(1));
                row_offsets.push(0);
                for y in 0..height {
                    let ws = y * wpl;
                    extract_row_runs(&all_words[ws..ws + wpl], width_u32, &mut runs);
                    row_offsets.push(runs.len());
                }
                (runs, row_offsets)
            };

        let total_runs = runs.len();
        let _ = u32::try_from(total_runs).expect("component map contains more than u32::MAX runs");
        let mut parents: Vec<u32> = (0..total_runs as u32).collect();

        for y in 1..height {
            let previous_start = row_offsets[y - 1];
            let previous_end = row_offsets[y];
            let row_start = row_offsets[y];
            let row_end = row_offsets[y + 1];
            if previous_start < previous_end && row_start < row_end {
                let mut previous = previous_start;
                for current in row_start..row_end {
                    let cur_start = runs[current].start;
                    let cur_end = runs[current].end;
                    let cur_node = current as u32;
                    // Half-open [a, b) and [c, d) runs are 8-connected across
                    // adjacent rows when c <= b and a <= d. Equality is the
                    // one-pixel horizontal offset of a diagonal contact.
                    while previous < previous_end && runs[previous].end < cur_start {
                        previous = previous.wrapping_add(1);
                    }
                    let mut candidate = previous;
                    let mut cur_root = cur_node;
                    while candidate < previous_end && runs[candidate].start <= cur_end {
                        let cand_root = find(&mut parents, candidate as u32);
                        if cand_root != cur_root {
                            if cand_root < cur_root {
                                parents[cur_root as usize] = cand_root;
                                cur_root = cand_root;
                            } else {
                                parents[cand_root as usize] = cur_root;
                            }
                        }
                        candidate = candidate.wrapping_add(1);
                    }
                }
            }
        }

        // Because every union links the larger root under the smaller root,
        // `parents[i] <= i` holds for every run `i`, with equality iff `i` is
        // the minimum-index root of its component. Visiting runs in ascending
        // index order therefore resolves every run's final 1-based label in a
        // single O(1) lookup, reusing `parents` in-place without `find()`.
        let mut components = Vec::<Component>::with_capacity((total_runs / 8).min(65_536));
        for y in 0..height {
            let row_start = row_offsets[y];
            let row_end = row_offsets[y + 1];
            for (offset, stored_run) in runs[row_start..row_end].iter_mut().enumerate() {
                let run_index = row_start.wrapping_add(offset);
                let run_start = stored_run.start as usize;
                let run_end = stored_run.end as usize;
                let parent = parents[run_index] as usize;
                let label = if parent == run_index {
                    let label = u32::try_from(components.len().wrapping_add(1))
                        .expect("component map contains more than u32::MAX components");
                    parents[run_index] = label;
                    components.push(Component {
                        label,
                        area: run_end.wrapping_sub(run_start),
                        left: run_start,
                        top: y,
                        right: run_end.wrapping_sub(1),
                        bottom: y,
                    });
                    stored_run.label = label;
                    continue;
                } else {
                    let label = parents[parent];
                    parents[run_index] = label;
                    label
                };
                stored_run.label = label;
                let component = &mut components[(label as usize).wrapping_sub(1)];
                component.area = component.area.wrapping_add(run_end.wrapping_sub(run_start));
                let run_right = run_end.wrapping_sub(1);
                if run_start < component.left {
                    component.left = run_start;
                }
                if run_right > component.right {
                    component.right = run_right;
                }
                component.bottom = y;
            }
        }

        Self {
            width: image.width(),
            height: image.height(),
            row_offsets,
            runs,
            components,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn label_at(&self, x: usize, y: usize) -> u32 {
        let row = &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]];
        let candidate = row.partition_point(|run| run.end as usize <= x);
        row.get(candidate)
            .filter(|run| run.start as usize <= x)
            .map_or(0, |run| run.label)
    }

    pub fn components(&self) -> &[Component] {
        &self.components
    }

    /// Stream one component in row order without copying other labels' runs.
    pub fn pixels_for(&self, label: u32) -> impl Iterator<Item = (usize, usize)> + Clone + '_ {
        let c = &self.components[label as usize - 1];
        (c.top..=c.bottom).flat_map(move |y| {
            let row = &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]];
            let first = row.partition_point(|run| run.end as usize <= c.left);
            row[first..]
                .iter()
                .take_while(move |r| r.start as usize <= c.right)
                .filter(move |r| r.label == label)
                .flat_map(move |r| (r.start as usize..r.end as usize).map(move |x| (x, y)))
        })
    }

    /// Visits every labeled horizontal run `(y, start, end, label)` in row-major order.
    #[inline]
    pub fn for_each_run(&self, mut visit: impl FnMut(usize, usize, usize, u32)) {
        for y in 0..self.height {
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                visit(y, run.start as usize, run.end as usize, run.label);
            }
        }
    }

    /// Groups all runs by 1-based component label in a single O(total_runs) CSR pass.
    pub fn runs_by_component(&self) -> ComponentRuns {
        let count = self.components.len();
        let mut counts = vec![0usize; count + 1];
        for run in &self.runs {
            counts[run.label as usize] += 1;
        }
        let mut offsets = vec![0usize; count + 2];
        let mut running = 0usize;
        for label in 0..=count {
            offsets[label] = running;
            running += counts[label];
        }
        offsets[count + 1] = running;
        let mut write_pos = offsets[..=count].to_vec();
        let mut grouped = vec![(0u32, 0u32, 0u32); running];
        for y in 0..self.height {
            let y_u32 = y as u32;
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                let label = run.label as usize;
                let idx = write_pos[label];
                grouped[idx] = (y_u32, run.start, run.end);
                write_pos[label] = idx + 1;
            }
        }
        ComponentRuns {
            offsets,
            runs: grouped,
        }
    }

    /// Maximum value under each foreground component. Iterating stored runs
    /// avoids a full-page label lookup for every white pixel.
    pub fn maximum_values_by_component(&self, values: &[u32]) -> Vec<u32> {
        assert_eq!(values.len(), self.width.saturating_mul(self.height));
        let mut maxima = vec![0u32; self.components.len() + 1];
        for y in 0..self.height {
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                let target = &mut maxima[run.label as usize];
                for x in run.start as usize..run.end as usize {
                    *target = (*target).max(values[y * self.width + x]);
                }
            }
        }
        maxima
    }

    /// Sums of the x and of the y coordinates of each foreground component's
    /// pixels. A run of n pixels on row y adds n * y and the arithmetic
    /// series of its columns, so no pixel is visited one at a time.
    pub fn coordinate_sums_by_component(&self) -> (Vec<u64>, Vec<u64>) {
        let mut sums_x = vec![0u64; self.components.len() + 1];
        let mut sums_y = vec![0u64; self.components.len() + 1];
        for y in 0..self.height {
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                let (start, end) = (u64::from(run.start), u64::from(run.end));
                sums_x[run.label as usize] += (start + end - 1) * (end - start) / 2;
                sums_y[run.label as usize] += y as u64 * (end - start);
            }
        }
        (sums_x, sums_y)
    }

    /// Luminance sum and sample count under each foreground component.
    pub fn gray_sums_by_component(&self, image: &GrayImage) -> (Vec<u64>, Vec<usize>) {
        assert_eq!((image.width(), image.height()), (self.width, self.height));
        let mut sums = vec![0u64; self.components.len() + 1];
        let mut counts = vec![0usize; self.components.len() + 1];
        for y in 0..self.height {
            let row = image.row(y);
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                let label = run.label as usize;
                let start = run.start as usize;
                let end = run.end as usize;
                let mut run_sum = 0u64;
                for &sample in &row[start..end] {
                    run_sum += u64::from(sample);
                }
                sums[label] += run_sum;
                counts[label] += end - start;
            }
        }
        (sums, counts)
    }

    /// Maximum squared Euclidean distance from each foreground component's black
    /// pixels to the nearest in-bounds white pixel.
    ///
    /// Bit-identical to `self.maximum_values_by_component(&squared_euclidean_distance(&image.invert()))`,
    /// but evaluates only foreground runs without inverting or allocating a
    /// full-page distance field.
    pub fn maximum_inscribed_radius_squared(&self, image: &BinaryImage) -> Vec<u32> {
        assert_eq!((image.width(), image.height()), (self.width, self.height));
        let mut maxima = vec![0u32; self.components.len() + 1];
        if self.components.is_empty() || self.width == 0 || self.height == 0 {
            return maxima;
        }
        let total_pixels = self.width.saturating_mul(self.height);
        if self.components.len() == 1 && self.components[0].area == total_pixels {
            maxima[1] = u32::MAX;
            return maxima;
        }
        // Any row that is 100% black has no in-row white boundary to scope the
        // 1D envelope; fall back cleanly to the exact full-image transform.
        let width_u32 = self.width as u32;
        if self
            .runs
            .iter()
            .any(|run| run.start == 0 && run.end == width_u32)
        {
            let distances = squared_euclidean_distance(&image.invert());
            return self.maximum_values_by_component(&distances);
        }

        let words = image.words();
        let wpl = image.words_per_line();
        let width = self.width;
        let height = self.height;
        let component_count = self.components.len();

        let eval_rows = |y0: usize, y1: usize, out_maxima: &mut [u32]| {
            let mut values = Vec::<i64>::new();
            let mut scratch = TransformScratch::new(64);
            for y in y0..y1 {
                for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                    let start = run.start as usize;
                    let end = run.end as usize;
                    let len = end.wrapping_sub(start);
                    let label = run.label as usize;
                    let has_left = start > 0;
                    let has_right = end < width;

                    if has_left && has_right && len <= 2 {
                        if out_maxima[label] == 0 {
                            out_maxima[label] = 1;
                        }
                        continue;
                    }
                    if has_left && has_right && (len == 3 || len == 4) {
                        let current_max = out_maxima[label];
                        if current_max >= 4 {
                            continue;
                        }
                        let up_dn = |x: usize| -> bool {
                            let w = x >> 5;
                            let bit = 1u32 << (31 - (x & 31));
                            let up = if y > 0 {
                                words[(y - 1) * wpl + w]
                            } else {
                                u32::MAX
                            };
                            let dn = if y + 1 < height {
                                words[(y + 1) * wpl + w]
                            } else {
                                u32::MAX
                            };
                            (up & dn & bit) != 0
                        };
                        let a = up_dn(start);
                        let b = up_dn(start + 1);
                        let c = up_dn(start + 2);
                        let mut best = current_max.max(1);
                        if len == 3 {
                            if b {
                                best = best.max(if a && c { 4 } else { 2 });
                            }
                        } else {
                            let d = up_dn(start + 3);
                            if b {
                                best = best.max(if a && c { 4 } else { 2 });
                            }
                            if c {
                                best = best.max(if b && d { 4 } else { 2 });
                            }
                        }
                        out_maxima[label] = best;
                        continue;
                    }

                    // Every pixel in this run is within `cap` horizontal steps of
                    // an in-row white pixel (`start - 1` and/or `end`), so no
                    // vertical distance >= `cap` can improve any pixel in the run.
                    let cap = if has_left && has_right {
                        len.div_ceil(2)
                    } else {
                        len
                    };
                    let cap_sq = (cap as u64).saturating_mul(cap as u64);
                    let current_max = out_maxima[label];
                    if u64::from(current_max) >= cap_sq {
                        continue;
                    }

                    let left_pad = usize::from(has_left);
                    let right_pad = usize::from(has_right);
                    let span_len = len + left_pad + right_pad;
                    let cap_sq_i64 = cap_sq.min(i64::MAX as u64) as i64;
                    values.clear();
                    values.resize(span_len, cap_sq_i64);
                    if has_left {
                        values[0] = 0;
                    }
                    if has_right {
                        values[span_len - 1] = 0;
                    }

                    let first_w = start / 32;
                    let last_w = (end - 1) / 32;
                    let current_max_i64 = i64::from(current_max);
                    let mut any_exceeds = false;

                    for w in first_w..=last_w {
                        let word_x = w * 32;
                        let bit_start = start.saturating_sub(word_x);
                        let bit_end = (end - word_x).min(32);
                        let left_mask = u32::MAX >> bit_start;
                        let right_mask = if bit_end == 32 {
                            u32::MAX
                        } else {
                            u32::MAX << (32 - bit_end)
                        };
                        let mut alive = left_mask & right_mask;
                        let mut d = 1usize;
                        while d < cap && alive != 0 {
                            let up = if d <= y {
                                words[(y - d) * wpl + w]
                            } else {
                                u32::MAX
                            };
                            let dn = if y + d < height {
                                words[(y + d) * wpl + w]
                            } else {
                                u32::MAX
                            };
                            let mut hit = alive & !(up & dn);
                            if hit != 0 {
                                let d_sq = (d as i64) * (d as i64);
                                if d_sq > current_max_i64 {
                                    any_exceeds = true;
                                }
                                alive &= !hit;
                                while hit != 0 {
                                    let bit = hit.leading_zeros() as usize;
                                    hit &= !(1u32 << (31 - bit));
                                    let x = word_x + bit;
                                    values[left_pad + (x - start)] = d_sq;
                                }
                            }
                            d += 1;
                        }
                        if alive != 0 {
                            // Remaining bits stayed black up to `cap`, so their
                            // stored `cap_sq_i64` strictly exceeds `current_max`.
                            any_exceeds = true;
                        }
                    }

                    if !any_exceeds {
                        continue;
                    }

                    transform_1d(&values, &mut scratch);
                    let mut best = current_max;
                    for &dist in &scratch.output[left_pad..left_pad + len] {
                        let dist_u32 = dist.min(u32::MAX as i64) as u32;
                        if dist_u32 > best {
                            best = dist_u32;
                        }
                    }
                    out_maxima[label] = best;
                }
            }
        };

        let threads = crate::parallel::current_num_threads();
        if threads > 1 && height >= 256 && self.runs.len() >= 8_192 && component_count <= 65_536 {
            let num_bands = (threads.saturating_mul(2)).min(height / 64).max(2);
            let band_rows = height.div_ceil(num_bands);
            let partials: Vec<Vec<u32>> = (0..num_bands)
                .into_par_iter()
                .map(|band| {
                    let y0 = band * band_rows;
                    let y1 = (y0 + band_rows).min(height);
                    let mut local = vec![0u32; component_count + 1];
                    if y0 < y1 {
                        eval_rows(y0, y1, &mut local);
                    }
                    local
                })
                .collect();
            for partial in partials {
                for (dst, src) in maxima.iter_mut().zip(partial) {
                    if src > *dst {
                        *dst = src;
                    }
                }
            }
        } else {
            eval_rows(0, height, &mut maxima);
        }
        maxima
    }

    /// Exact squared Euclidean distance from every foreground pixel to the
    /// nearest background (white) pixel, returning `0` on white pixels.
    /// Bit-identical to `squared_euclidean_distance(&image.invert())` without
    /// allocating an inverted image or transforming background pixels.
    pub fn squared_euclidean_distance_to_white(&self, image: &BinaryImage) -> Vec<u32> {
        assert_eq!((image.width(), image.height()), (self.width, self.height));
        let mut out = vec![0u32; self.width.saturating_mul(self.height)];
        if self.components.is_empty() || self.width == 0 || self.height == 0 {
            return out;
        }
        let width_u32 = self.width as u32;
        if self
            .runs
            .iter()
            .any(|run| run.start == 0 && run.end == width_u32)
        {
            return squared_euclidean_distance(&image.invert());
        }

        let words = image.words();
        let wpl = image.words_per_line();
        let width = self.width;
        let height = self.height;
        let mut values = Vec::<i64>::new();
        let mut scratch = TransformScratch::new(64);

        for y in 0..height {
            let row_out = &mut out[y * width..(y + 1) * width];
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                let start = run.start as usize;
                let end = run.end as usize;
                let len = end - start;
                let has_left = start > 0;
                let has_right = end < width;

                if has_left && has_right && len <= 2 {
                    row_out[start..end].fill(1);
                    continue;
                }
                if has_left && has_right && (len == 3 || len == 4) {
                    let up_dn = |x: usize| -> bool {
                        let w = x >> 5;
                        let bit = 1u32 << (31 - (x & 31));
                        let up = if y > 0 {
                            words[(y - 1) * wpl + w]
                        } else {
                            u32::MAX
                        };
                        let dn = if y + 1 < height {
                            words[(y + 1) * wpl + w]
                        } else {
                            u32::MAX
                        };
                        (up & dn & bit) != 0
                    };
                    let a = up_dn(start);
                    let b = up_dn(start + 1);
                    let c = up_dn(start + 2);
                    row_out[start] = 1;
                    if len == 3 {
                        row_out[start + 1] = if !b {
                            1
                        } else if a && c {
                            4
                        } else {
                            2
                        };
                        row_out[start + 2] = 1;
                    } else {
                        let d = up_dn(start + 3);
                        row_out[start + 1] = if !b {
                            1
                        } else if a && c {
                            4
                        } else {
                            2
                        };
                        row_out[start + 2] = if !c {
                            1
                        } else if b && d {
                            4
                        } else {
                            2
                        };
                        row_out[start + 3] = 1;
                    }
                    continue;
                }

                let cap = if has_left && has_right {
                    len.div_ceil(2)
                } else {
                    len
                };
                let cap_sq = (cap as u64).saturating_mul(cap as u64);
                let left_pad = usize::from(has_left);
                let right_pad = usize::from(has_right);
                let span_len = len + left_pad + right_pad;
                let cap_sq_i64 = cap_sq.min(i64::MAX as u64) as i64;
                values.clear();
                values.resize(span_len, cap_sq_i64);
                if has_left {
                    values[0] = 0;
                }
                if has_right {
                    values[span_len - 1] = 0;
                }

                let first_w = start / 32;
                let last_w = (end - 1) / 32;
                for w in first_w..=last_w {
                    let word_x = w * 32;
                    let bit_start = start.saturating_sub(word_x);
                    let bit_end = (end - word_x).min(32);
                    let left_mask = u32::MAX >> bit_start;
                    let right_mask = if bit_end == 32 {
                        u32::MAX
                    } else {
                        u32::MAX << (32 - bit_end)
                    };
                    let mut alive = left_mask & right_mask;
                    let mut d = 1usize;
                    while d < cap && alive != 0 {
                        let up = if d <= y {
                            words[(y - d) * wpl + w]
                        } else {
                            u32::MAX
                        };
                        let dn = if y + d < height {
                            words[(y + d) * wpl + w]
                        } else {
                            u32::MAX
                        };
                        let mut hit = alive & !(up & dn);
                        if hit != 0 {
                            let d_sq = (d as i64) * (d as i64);
                            alive &= !hit;
                            while hit != 0 {
                                let bit = hit.leading_zeros() as usize;
                                hit &= !(1u32 << (31 - bit));
                                let x = word_x + bit;
                                values[left_pad + (x - start)] = d_sq;
                            }
                        }
                        d += 1;
                    }
                }

                transform_1d(&values, &mut scratch);
                for (dst, &dist) in row_out[start..end]
                    .iter_mut()
                    .zip(&scratch.output[left_pad..left_pad + len])
                {
                    *dst = dist.min(u32::MAX as i64) as u32;
                }
            }
        }
        out
    }

    /// Finds positive 3x3 local maxima in a distance-to-white field produced for
    /// this component map (zero on background pixels). Visits only foreground runs
    /// and returns results bit-identical to `distance::find_peaks`.
    pub fn find_distance_peaks(&self, distances: &[u32]) -> Vec<(usize, usize)> {
        let width = self.width;
        let height = self.height;
        assert_eq!(distances.len(), width.saturating_mul(height));
        if self.runs.is_empty() || width == 0 || height == 0 {
            return Vec::new();
        }
        let mut maxima = BinaryImage::new(width, height);
        let words_per_line = maxima.words_per_line();
        let maxima_words = maxima.words_mut();
        for y in 0..height {
            let row_runs = &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]];
            if row_runs.is_empty() {
                continue;
            }
            let prev = (y > 0).then(|| &distances[(y - 1) * width..y * width]);
            let curr = &distances[y * width..(y + 1) * width];
            let next = (y + 1 < height).then(|| &distances[(y + 1) * width..(y + 2) * width]);
            let row_words = &mut maxima_words[y * words_per_line..(y + 1) * words_per_line];
            if let (Some(prev), Some(next)) = (prev, next) {
                for run in row_runs {
                    let start = run.start as usize;
                    let end = run.end as usize;
                    let mut x = start;
                    if x == 0 {
                        if is_border_maximum(Some(prev), curr, Some(next), 0, width) {
                            row_words[0] |= 1u32 << 31;
                        }
                        x = 1;
                    }
                    let inner_end = end.min(width.saturating_sub(1));
                    while x < inner_end {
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
                    if end == width && end > start && end > 1 {
                        let last_x = width - 1;
                        if is_border_maximum(Some(prev), curr, Some(next), last_x, width) {
                            row_words[last_x >> 5] |= 1u32 << (31 - (last_x & 31));
                        }
                    }
                }
            } else {
                for run in row_runs {
                    for x in run.start as usize..run.end as usize {
                        if is_border_maximum(prev, curr, next, x, width) {
                            row_words[x >> 5] |= 1u32 << (31 - (x & 31));
                        }
                    }
                }
            }
        }
        extract_peaks_from_maxima(&maxima, distances, width, height)
    }

    /// Black `mask` pixels under each foreground component.
    pub fn mask_counts_by_component(&self, mask: &BinaryImage) -> Vec<usize> {
        assert_eq!((mask.width(), mask.height()), (self.width, self.height));
        let mut counts = vec![0usize; self.components.len() + 1];
        let words_per_line = mask.words_per_line();
        let mask_words = mask.words();
        for y in 0..self.height {
            let row_words = &mask_words[y * words_per_line..(y + 1) * words_per_line];
            for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                counts[run.label as usize] +=
                    count_black_run(row_words, run.start as usize, run.end as usize);
            }
        }
        counts
    }

    pub fn retain(&self, keep: impl Fn(&Component) -> bool) -> BinaryImage {
        let mut accepted = vec![false; self.components.len() + 1];
        for component in &self.components {
            accepted[component.label as usize] = keep(component);
        }
        let mut image = BinaryImage::new(self.width, self.height);
        let wpl = image.words_per_line();
        if wpl == 0 || self.height == 0 {
            return image;
        }
        if crate::parallel::current_num_threads() > 1
            && self.height >= 256
            && self.runs.len() >= 8_192
        {
            const BAND_ROWS: usize = 64;
            let row_offsets = &self.row_offsets;
            let runs = &self.runs;
            let accepted = &accepted;
            image
                .words_mut()
                .par_chunks_mut(wpl * BAND_ROWS)
                .enumerate()
                .for_each(|(band_idx, band)| {
                    let y0 = band_idx * BAND_ROWS;
                    for (dy, row_words) in band.chunks_exact_mut(wpl).enumerate() {
                        let y = y0.wrapping_add(dy);
                        for run in &runs[row_offsets[y]..row_offsets[y + 1]] {
                            if accepted[run.label as usize] {
                                set_black_run_in_row(
                                    row_words,
                                    run.start as usize,
                                    run.end as usize,
                                );
                            }
                        }
                    }
                });
        } else {
            let words = image.words_mut();
            for y in 0..self.height {
                let row_words = &mut words[y * wpl..(y + 1) * wpl];
                for run in &self.runs[self.row_offsets[y]..self.row_offsets[y + 1]] {
                    if accepted[run.label as usize] {
                        set_black_run_in_row(row_words, run.start as usize, run.end as usize);
                    }
                }
            }
        }
        image
    }
}

fn extract_row_runs(words: &[u32], width: u32, runs: &mut Vec<Run>) {
    let width_usize = width as usize;
    let full_words = (width_usize >> 5).min(words.len());
    let mut prev_end = u32::MAX;
    let mut word_index = 0usize;
    while word_index + 4 <= full_words {
        if (words[word_index]
            | words[word_index + 1]
            | words[word_index + 2]
            | words[word_index + 3])
            == 0
        {
            word_index = word_index.wrapping_add(4);
            continue;
        }
        let end_chunk = word_index.wrapping_add(4);
        while word_index < end_chunk {
            let source_word = words[word_index];
            if source_word != 0 {
                let base = (word_index << 5) as u32;
                if source_word == u32::MAX {
                    let end = base.wrapping_add(32);
                    if prev_end == base {
                        runs.last_mut().unwrap().end = end;
                    } else {
                        runs.push(Run {
                            start: base,
                            end,
                            label: 0,
                        });
                    }
                    prev_end = end;
                } else {
                    let mut word = source_word;
                    let mut consumed = 0u32;
                    while word != 0 {
                        let zeros = word.leading_zeros();
                        consumed = consumed.wrapping_add(zeros);
                        word <<= zeros;
                        let ones = word.leading_ones();
                        let start = base.wrapping_add(consumed);
                        let end = start.wrapping_add(ones);
                        if prev_end == start {
                            runs.last_mut().unwrap().end = end;
                        } else {
                            runs.push(Run {
                                start,
                                end,
                                label: 0,
                            });
                        }
                        prev_end = end;
                        consumed = consumed.wrapping_add(ones);
                        word <<= ones;
                    }
                }
            }
            word_index = word_index.wrapping_add(1);
        }
    }
    while word_index < full_words {
        let source_word = words[word_index];
        if source_word != 0 {
            let base = (word_index << 5) as u32;
            if source_word == u32::MAX {
                let end = base.wrapping_add(32);
                if prev_end == base {
                    runs.last_mut().unwrap().end = end;
                } else {
                    runs.push(Run {
                        start: base,
                        end,
                        label: 0,
                    });
                }
                prev_end = end;
            } else {
                let mut word = source_word;
                let mut consumed = 0u32;
                while word != 0 {
                    let zeros = word.leading_zeros();
                    consumed = consumed.wrapping_add(zeros);
                    word <<= zeros;
                    let ones = word.leading_ones();
                    let start = base.wrapping_add(consumed);
                    let end = start.wrapping_add(ones);
                    if prev_end == start {
                        runs.last_mut().unwrap().end = end;
                    } else {
                        runs.push(Run {
                            start,
                            end,
                            label: 0,
                        });
                    }
                    prev_end = end;
                    consumed = consumed.wrapping_add(ones);
                    word <<= ones;
                }
            }
        }
        word_index = word_index.wrapping_add(1);
    }
    let rem_bits = width_usize & 31;
    if rem_bits != 0 && full_words < words.len() {
        let valid_mask = !0u32 << (32 - rem_bits);
        let mut word = words[full_words] & valid_mask;
        if word != 0 {
            let base = (full_words << 5) as u32;
            let mut consumed = 0u32;
            while word != 0 {
                let zeros = word.leading_zeros();
                consumed = consumed.wrapping_add(zeros);
                word <<= zeros;
                let ones = word.leading_ones();
                let start = base.wrapping_add(consumed);
                let end = start.wrapping_add(ones);
                if prev_end == start {
                    runs.last_mut().unwrap().end = end;
                } else {
                    runs.push(Run {
                        start,
                        end,
                        label: 0,
                    });
                }
                prev_end = end;
                consumed = consumed.wrapping_add(ones);
                word <<= ones;
            }
        }
    }
}

#[inline(always)]
fn find(parents: &mut [u32], mut node: u32) -> u32 {
    while parents[node as usize] != node {
        let parent = parents[node as usize];
        let grand = parents[parent as usize];
        parents[node as usize] = grand;
        node = grand;
    }
    node
}

fn count_black_run(row_words: &[u32], start: usize, end: usize) -> usize {
    if start >= end {
        return 0;
    }
    let first = start / 32;
    let last = (end - 1) / 32;
    let left_mask = u32::MAX >> (start % 32);
    let end_offset = end % 32;
    let right_mask = if end_offset == 0 {
        u32::MAX
    } else {
        u32::MAX << (32 - end_offset)
    };
    if first == last {
        return (row_words[first] & left_mask & right_mask).count_ones() as usize;
    }
    let mut count = (row_words[first] & left_mask).count_ones() as usize;
    for &word in &row_words[first + 1..last] {
        count += word.count_ones() as usize;
    }
    count + (row_words[last] & right_mask).count_ones() as usize
}

#[inline]
fn set_black_run_in_row(row_words: &mut [u32], start: usize, end: usize) {
    let first = start >> 5;
    let last = (end - 1) >> 5;
    let left_mask = u32::MAX >> (start & 31);
    let end_offset = end & 31;
    let right_mask = if end_offset == 0 {
        u32::MAX
    } else {
        u32::MAX << (32 - end_offset)
    };
    if first == last {
        row_words[first] |= left_mask & right_mask;
        return;
    }
    row_words[first] |= left_mask;
    if first + 1 < last {
        row_words[first + 1..last].fill(u32::MAX);
    }
    row_words[last] |= right_mask;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        time::{Duration, Instant},
    };

    #[derive(Debug)]
    struct ReferenceMap {
        width: usize,
        height: usize,
        labels: Vec<u32>,
        components: Vec<Component>,
    }

    impl ReferenceMap {
        fn from_binary(image: &BinaryImage) -> Self {
            let mut labels = vec![0u32; image.width().saturating_mul(image.height())];
            let mut components = Vec::new();
            let mut queue = VecDeque::new();
            for y in 0..image.height() {
                for x in 0..image.width() {
                    if !image.get(x, y) || labels[y * image.width() + x] != 0 {
                        continue;
                    }
                    let label = (components.len() + 1) as u32;
                    labels[y * image.width() + x] = label;
                    queue.push_back((x, y));
                    let mut component = Component {
                        label,
                        area: 0,
                        left: x,
                        top: y,
                        right: x,
                        bottom: y,
                    };
                    while let Some((cx, cy)) = queue.pop_front() {
                        component.area += 1;
                        component.left = component.left.min(cx);
                        component.right = component.right.max(cx);
                        component.top = component.top.min(cy);
                        component.bottom = component.bottom.max(cy);
                        for ny in cy.saturating_sub(1)..=(cy + 1).min(image.height() - 1) {
                            for nx in cx.saturating_sub(1)..=(cx + 1).min(image.width() - 1) {
                                let index = ny * image.width() + nx;
                                if image.get(nx, ny) && labels[index] == 0 {
                                    labels[index] = label;
                                    queue.push_back((nx, ny));
                                }
                            }
                        }
                    }
                    components.push(component);
                }
            }
            Self {
                width: image.width(),
                height: image.height(),
                labels,
                components,
            }
        }

        fn label_at(&self, x: usize, y: usize) -> u32 {
            self.labels[y * self.width + x]
        }

        fn retain(&self, keep: impl Fn(&Component) -> bool) -> BinaryImage {
            let mut accepted = vec![false; self.components.len() + 1];
            for component in &self.components {
                accepted[component.label as usize] = keep(component);
            }
            let mut image = BinaryImage::new(self.width, self.height);
            for y in 0..self.height {
                for x in 0..self.width {
                    let label = self.label_at(x, y) as usize;
                    image.set(x, y, label != 0 && accepted[label]);
                }
            }
            image
        }
    }

    fn next_random(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state
    }

    fn assert_equivalent(image: &BinaryImage) {
        let expected = ReferenceMap::from_binary(image);
        let actual = ComponentMap::from_binary(image);
        assert_eq!(
            (actual.width(), actual.height()),
            (image.width(), image.height())
        );
        assert_eq!(actual.components().len(), expected.components.len());

        let mut actual_to_expected = vec![0u32; actual.components().len() + 1];
        let mut expected_to_actual = vec![0u32; expected.components.len() + 1];
        // Per-pixel coordinate sums, as callers summed them before runs did.
        let mut pixel_sums = vec![(0u64, 0u64); actual.components().len() + 1];
        for y in 0..image.height() {
            for x in 0..image.width() {
                let actual_label = actual.label_at(x, y);
                let expected_label = expected.label_at(x, y);
                assert_eq!(actual_label == 0, expected_label == 0);
                if actual_label != 0 {
                    pixel_sums[actual_label as usize].0 += x as u64;
                    pixel_sums[actual_label as usize].1 += y as u64;
                    let mapped = &mut actual_to_expected[actual_label as usize];
                    if *mapped == 0 {
                        *mapped = expected_label;
                    }
                    assert_eq!(*mapped, expected_label);
                    let reverse = &mut expected_to_actual[expected_label as usize];
                    if *reverse == 0 {
                        *reverse = actual_label;
                    }
                    assert_eq!(*reverse, actual_label);
                }
            }
        }

        let (sums_x, sums_y) = actual.coordinate_sums_by_component();
        assert_eq!(
            sums_x.into_iter().zip(sums_y).collect::<Vec<_>>(),
            pixel_sums
        );

        let mut actual_stats = actual
            .components()
            .iter()
            .map(|component| {
                (
                    component.area,
                    component.left,
                    component.top,
                    component.right,
                    component.bottom,
                )
            })
            .collect::<Vec<_>>();
        let mut expected_stats = expected
            .components
            .iter()
            .map(|component| {
                (
                    component.area,
                    component.left,
                    component.top,
                    component.right,
                    component.bottom,
                )
            })
            .collect::<Vec<_>>();
        actual_stats.sort_unstable();
        expected_stats.sort_unstable();
        assert_eq!(actual_stats, expected_stats);

        let keep = |component: &Component| {
            (component.area + component.left + component.top + component.bottom).is_multiple_of(3)
        };
        assert_eq!(actual.retain(keep), expected.retain(keep));
    }

    #[test]
    fn labels_diagonal_pixels_together() {
        let mut image = BinaryImage::new(5, 5);
        image.set(1, 1, true);
        image.set(2, 2, true);
        image.set(4, 4, true);
        let map = ComponentMap::from_binary(&image);
        assert_eq!(map.components().len(), 2);
        assert_eq!(map.components()[0].area, 2);
    }

    #[test]
    fn extracts_runs_across_word_boundaries_and_masks_padding() {
        let mut image = BinaryImage::new(67, 2);
        for x in 29..36 {
            image.set(x, 0, true);
        }
        for x in 35..67 {
            image.set(x, 1, true);
        }
        let map = ComponentMap::from_binary(&image);
        assert_eq!(map.components().len(), 1);
        assert_eq!(map.components()[0].area, 39);
        assert_eq!(map.retain(|_| true), image);
    }

    #[test]
    fn mask_counts_by_component_matches_per_pixel_across_word_boundaries() {
        let mut state = 0x4d41_534b_5f43_4e54_u64;
        // Exercise empty, single-bit, exact word boundaries, unaligned starts/ends,
        // multi-word spans, and partial tail words.
        for (width, height) in [
            (0, 0),
            (1, 1),
            (31, 4),
            (32, 4),
            (33, 5),
            (63, 6),
            (64, 6),
            (65, 7),
            (97, 9),
            (131, 11),
        ] {
            let mut image = BinaryImage::new(width, height);
            let mut mask = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, next_random(&mut state) >> 62 != 0);
                    mask.set(x, y, next_random(&mut state) >> 63 == 0);
                }
            }
            // Also inject targeted runs spanning exact and unaligned word boundaries.
            if width >= 97 && height >= 4 {
                for x in 0..width {
                    image.set(x, 0, false);
                    image.set(x, 1, false);
                    image.set(x, 2, false);
                    image.set(x, 3, false);
                }
                for (y, range) in [
                    (0, 0..32),
                    (0, 33..64),
                    (1, 31..33),
                    (1, 63..97),
                    (2, 5..95),
                    (3, 96..97),
                ] {
                    for x in range {
                        image.set(x, y, true);
                    }
                }
            }

            let map = ComponentMap::from_binary(&image);
            let actual = map.mask_counts_by_component(&mask);
            let mut expected = vec![0usize; map.components().len() + 1];
            for y in 0..height {
                for x in 0..width {
                    let label = map.label_at(x, y) as usize;
                    if label != 0 && mask.get(x, y) {
                        expected[label] += 1;
                    }
                }
            }
            assert_eq!(actual, expected, "width={width} height={height}");
        }
    }

    #[test]
    fn randomized_run_labeling_matches_reference_flood_fill() {
        let mut state = 0x4c43_475f_5255_4e53;
        for case in 0..180 {
            let width = (next_random(&mut state) as usize % 73) + usize::from(case % 17 != 0);
            let height = (next_random(&mut state) as usize % 41) + usize::from(case % 19 != 0);
            let threshold = next_random(&mut state) as u8;
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, next_random(&mut state) as u8 <= threshold);
                }
            }
            assert_equivalent(&image);
        }
    }

    #[test]
    fn maximum_inscribed_radius_squared_matches_full_distance_transform() {
        let mut state = 0x5241_4449_5553_5351;
        // Edge cases: empty, 1x1, all-black, border-touching, thick blocks, non-32-aligned widths.
        let mut cases = Vec::new();
        for (w, h) in [
            (0, 0),
            (1, 1),
            (1, 17),
            (17, 1),
            (31, 33),
            (32, 32),
            (33, 31),
            (65, 40),
        ] {
            cases.push(BinaryImage::new(w, h));
            let mut all_black = BinaryImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    all_black.set(x, y, true);
                }
            }
            cases.push(all_black);
            if w > 0 && h > 0 {
                let mut border = BinaryImage::new(w, h);
                for y in 0..h {
                    for x in 0..w.min(5) {
                        border.set(x, y, true);
                    }
                    for x in w.saturating_sub(4)..w {
                        border.set(x, y, true);
                    }
                }
                cases.push(border);
            }
        }
        // Randomized sparse, medium, dense, and blocky images.
        for case in 0..120 {
            let width = (next_random(&mut state) as usize % 97) + 1;
            let height = (next_random(&mut state) as usize % 65) + 1;
            let threshold = match case % 4 {
                0 => 20u8,
                1 => 96u8,
                2 => 180u8,
                _ => 240u8,
            };
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, (next_random(&mut state) as u8) < threshold);
                }
            }
            if case % 3 == 0 && width >= 12 && height >= 12 {
                // Stamp a thick solid rectangle to exercise deep interiors.
                for y in 2..(height - 2).min(18) {
                    for x in 2..(width - 2).min(24) {
                        image.set(x, y, true);
                    }
                }
            }
            cases.push(image);
        }
        for (idx, image) in cases.iter().enumerate() {
            let map = ComponentMap::from_binary(image);
            let full_expected = squared_euclidean_distance(&image.invert());
            let expected = map.maximum_values_by_component(&full_expected);
            let actual = map.maximum_inscribed_radius_squared(image);
            assert_eq!(
                actual,
                expected,
                "case {idx} ({}x{}) differed",
                image.width(),
                image.height()
            );
            let actual_full = map.squared_euclidean_distance_to_white(image);
            assert_eq!(
                actual_full,
                full_expected,
                "full distance-to-white case {idx} ({}x{}) differed",
                image.width(),
                image.height()
            );
        }
    }

    #[test]
    #[ignore = "benchmark-style comparison; run explicitly with --ignored --nocapture"]
    fn benchmark_run_labeling_on_noisy_4000_by_3000_page() {
        let mut state = 0x5045_5246_5f50_3343;
        let mut image = BinaryImage::new(4000, 3000);
        for y in 0..image.height() {
            for x in 0..image.width() {
                image.set(x, y, next_random(&mut state) >> 61 == 0);
            }
        }

        let started = Instant::now();
        let expected = ReferenceMap::from_binary(&image);
        let old_elapsed = started.elapsed();
        let started = Instant::now();
        let actual = ComponentMap::from_binary(&image);
        let new_elapsed = started.elapsed();
        assert_eq!(actual.components().len(), expected.components.len());
        assert!(old_elapsed > Duration::ZERO);
        assert!(new_elapsed > Duration::ZERO);
        eprintln!(
            "components 4000x3000 noisy: old={old_elapsed:?} new={new_elapsed:?} speedup={:.2}x components={}",
            old_elapsed.as_secs_f64() / new_elapsed.as_secs_f64(),
            actual.components().len()
        );
    }
}
