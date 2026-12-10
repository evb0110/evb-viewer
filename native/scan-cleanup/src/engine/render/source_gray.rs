//! The scan's own gray tone in output space, for the cuts that read it.

use super::*;

/// Renders `source` into output space with the scan's paper beyond it. The
/// renderer fills output past the scan with white; beside a shaded scan edge
/// a local cut reads that white as paper and inks the shading.
pub(super) fn render_source_gray(
    source: &GrayImage,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> GrayImage {
    if !render_plan.has_dewarp() && render_plan.is_enlarged() {
        let inverse = render_plan
            .affine_inverse()
            .expect("cleanup affine render plan is available");
        return render_affine_gray_bicubic(
            source,
            width,
            height,
            inverse,
            render_plan.region(),
            paper_reference(source),
        );
    }
    if render_plan.has_dewarp() {
        let render = |image: &GrayImage| {
            rasterize_inverse_area_with(image, width, height, |point| {
                render_plan.output_to_source(point)
            })
        };
        let mut gray = render(source);
        // White wherever the output lies past the scan, in proportion.
        let beyond = render(&GrayImage::new(source.width(), source.height(), 0));
        let paper_shortfall = u16::from(255 - paper_reference(source));
        for (value, &outside) in gray.data_mut().iter_mut().zip(beyond.data()) {
            *value =
                value.saturating_sub(((u16::from(outside) * paper_shortfall + 127) / 255) as u8);
        }
        return gray;
    }
    let paper_shortfall = u16::from(255 - paper_reference(source));
    if paper_shortfall == 0 {
        return render_affine_plane(source, render_plan, width, height);
    }
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    render_affine_gray_in_region_with_paper_fill(
        source,
        width,
        height,
        inverse,
        render_plan.region(),
        paper_shortfall,
    )
}

/// One gray plane through the plan's affine form: the leaf's own grid by area
/// sampling, an enlarged lattice by the bicubic sampler.
pub(super) fn render_affine_plane(
    image: &GrayImage,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> GrayImage {
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    if render_plan.is_enlarged() {
        render_affine_gray_bicubic(image, width, height, inverse, render_plan.region(), 255)
    } else {
        render_affine_gray_in_region(image, width, height, inverse, render_plan.region())
    }
}

/// Renders the colour plane clipped to the leaf's region. Enlarged bilevel
/// output publishes no colour, so it returns `None`.
pub(super) fn render_rgb(
    image: Option<&RgbImage>,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> Option<RgbImage> {
    let image = image.filter(|_| !render_plan.is_enlarged())?;
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    Some(render_affine_rgb_in_region(
        image,
        width,
        height,
        inverse,
        render_plan.region(),
    ))
}

pub(in crate::engine::render) fn render_affine_gray(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
) -> GrayImage {
    render_affine_gray_in_region(
        source,
        width,
        height,
        inverse,
        Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
    )
}

pub(in crate::engine::render) fn render_affine_gray_in_region(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
) -> GrayImage {
    let mut output = GrayImage::new(width, height, 255);
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        output
            .data_mut()
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                let source_y = y as isize + translate_y;
                if source_y < top || source_y >= bottom {
                    return;
                }
                for (x, target) in row.iter_mut().enumerate() {
                    let source_x = x as isize + translate_x;
                    if source_x >= left && source_x < right {
                        *target = source.get(source_x as usize, source_y as usize);
                    }
                }
            });
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.stride();
    output
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            for (x, target) in row.iter_mut().enumerate() {
                let interior = x >= interior_start && x < interior_end;
                let mut sum = 0u32;
                for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                    sum += if interior {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column;
                        let top = &source_data[base..base + 2];
                        let bottom = &source_data[base + source_stride..base + source_stride + 2];
                        let top_value = f32::from(top[0])
                            + (f32::from(top[1]) - f32::from(top[0])) * fraction_x;
                        let bottom_value = f32::from(bottom[0])
                            + (f32::from(bottom[1]) - f32::from(bottom[0])) * fraction_x;
                        (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32
                    } else {
                        u32::from(sample_bilinear_white_in_region(
                            source, *sample_x, *sample_y, left, right, top, bottom,
                        ))
                    };
                    *sample_x += step_x;
                    *sample_y += step_y;
                }
                *target = (sum / taps as u32) as u8;
            }
        });
    output
}

fn render_affine_gray_in_region_with_paper_fill(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
    paper_shortfall: u16,
) -> GrayImage {
    let outside_fill = (255 - paper_shortfall) as u8;
    let mut output = GrayImage::new(width, height, outside_fill);
    if width == 0 || height == 0 {
        return output;
    }
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        output
            .data_mut()
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                let source_y = y as isize + translate_y;
                if source_y < top || source_y >= bottom {
                    return;
                }
                for (x, target) in row.iter_mut().enumerate() {
                    let source_x = x as isize + translate_x;
                    if source_x >= left && source_x < right {
                        *target = source.get(source_x as usize, source_y as usize);
                    }
                }
            });
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.stride();
    output
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            let render_border =
                |slice: &mut [u8], mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS]| {
                    for target in slice {
                        let mut sum = 0u32;
                        let mut outside_sum = 0u32;
                        for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                            let (gray_tap, outside_tap) =
                                sample_bilinear_white_and_outside_in_region(
                                    source, *sample_x, *sample_y, left, right, top, bottom,
                                );
                            sum += u32::from(gray_tap);
                            outside_sum += u32::from(outside_tap);
                            *sample_x += step_x;
                            *sample_y += step_y;
                        }
                        let gray = (sum / taps as u32) as u8;
                        *target = if outside_sum == 0 {
                            gray
                        } else {
                            let outside = (outside_sum / taps as u32) as u8;
                            gray.saturating_sub(
                                ((u16::from(outside) * paper_shortfall + 127) / 255) as u8,
                            )
                        };
                    }
                };
            render_border(&mut row[..interior_start], &mut mapped);
            for target in &mut row[interior_start..interior_end] {
                let mut sum = 0u32;
                for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                    let position_x = *sample_x - 0.5;
                    let position_y = *sample_y - 0.5;
                    let column = position_x as usize;
                    let line = position_y as usize;
                    let fraction_x = (position_x - column as f64) as f32;
                    let fraction_y = (position_y - line as f64) as f32;
                    let base = line * source_stride + column;
                    let top = &source_data[base..base + 2];
                    let bottom = &source_data[base + source_stride..base + source_stride + 2];
                    let top_value =
                        f32::from(top[0]) + (f32::from(top[1]) - f32::from(top[0])) * fraction_x;
                    let bottom_value = f32::from(bottom[0])
                        + (f32::from(bottom[1]) - f32::from(bottom[0])) * fraction_x;
                    sum += (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32;
                    *sample_x += step_x;
                    *sample_y += step_y;
                }
                *target = (sum / taps as u32) as u8;
            }
            render_border(&mut row[interior_end..], &mut mapped);
        });
    output
}

#[inline]
fn sample_bilinear_white_and_outside_in_region(
    source: &GrayImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> (u8, u8) {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    if x0 + 1 < left || x0 >= right || y0 + 1 < top || y0 >= bottom {
        return (255, 255);
    }
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    if x0 >= left && x0 + 1 < right && y0 >= top && y0 + 1 < bottom {
        let sx = x0 as usize;
        let sy = y0 as usize;
        let top_row =
            f64::from(source.get(sx, sy)) * (1.0 - fx) + f64::from(source.get(sx + 1, sy)) * fx;
        let bottom_row = f64::from(source.get(sx, sy + 1)) * (1.0 - fx)
            + f64::from(source.get(sx + 1, sy + 1)) * fx;
        let gray = (top_row * (1.0 - fy) + bottom_row * fy)
            .round()
            .clamp(0.0, 255.0) as u8;
        return (gray, 0);
    }
    let sample_pair = |sx: isize, sy: isize| -> (f64, f64) {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            (255.0, 255.0)
        } else {
            (f64::from(source.get(sx as usize, sy as usize)), 0.0)
        }
    };
    let (g00, o00) = sample_pair(x0, y0);
    let (g10, o10) = sample_pair(x0 + 1, y0);
    let (g01, o01) = sample_pair(x0, y0 + 1);
    let (g11, o11) = sample_pair(x0 + 1, y0 + 1);
    let top_row = g00 * (1.0 - fx) + g10 * fx;
    let bottom_row = g01 * (1.0 - fx) + g11 * fx;
    let gray = (top_row * (1.0 - fy) + bottom_row * fy)
        .round()
        .clamp(0.0, 255.0) as u8;
    let outside_top = o00 * (1.0 - fx) + o10 * fx;
    let outside_bottom = o01 * (1.0 - fx) + o11 * fx;
    let outside = (outside_top * (1.0 - fy) + outside_bottom * fy)
        .round()
        .clamp(0.0, 255.0) as u8;
    (gray, outside)
}

#[cfg(test)]
pub(in crate::engine::render) fn interior_column_span(
    starts: &[(f64, f64)],
    step_x: f64,
    step_y: f64,
    width: usize,
    source_width: usize,
    source_height: usize,
) -> (usize, usize) {
    interior_column_span_in_region(
        starts,
        step_x,
        step_y,
        width,
        0,
        source_width as isize,
        0,
        source_height as isize,
    )
}

#[allow(clippy::too_many_arguments)]
fn interior_column_span_in_region(
    starts: &[(f64, f64)],
    step_x: f64,
    step_y: f64,
    width: usize,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> (usize, usize) {
    let axis_span =
        |start: f64, step: f64, low_bound: f64, high_bound: f64| -> Option<(f64, f64)> {
            if high_bound < low_bound {
                return None;
            }
            if step == 0.0 {
                return (start >= low_bound && start <= high_bound)
                    .then_some((f64::NEG_INFINITY, f64::INFINITY));
            }
            let first = (low_bound - start) / step;
            let second = (high_bound - start) / step;
            Some(if step > 0.0 {
                (first, second)
            } else {
                (second, first)
            })
        };
    let mut low = 0.0_f64;
    let mut high = width as f64;
    let low_x = left as f64 + 0.5;
    let high_x = right as f64 - 1.5;
    let low_y = top as f64 + 0.5;
    let high_y = bottom as f64 - 1.5;
    for &(start_x, start_y) in starts {
        match (
            axis_span(start_x, step_x, low_x, high_x),
            axis_span(start_y, step_y, low_y, high_y),
        ) {
            (Some(x_span), Some(y_span)) => {
                low = low.max(x_span.0).max(y_span.0);
                high = high.min(x_span.1).min(y_span.1);
            }
            _ => return (0, 0),
        }
    }
    // One column of slack on each side absorbs the rounding of the span itself.
    let first = (low.ceil().max(0.0) as usize).saturating_add(1);
    let last = (high.floor().max(0.0) as usize)
        .min(width)
        .saturating_sub(1);
    if first < last {
        (first, last)
    } else {
        (0, 0)
    }
}

pub(in crate::engine::render) fn sample_bilinear_white(source: &GrayImage, x: f64, y: f64) -> u8 {
    sample_bilinear_white_in_region(
        source,
        x,
        y,
        0,
        source.width() as isize,
        0,
        source.height() as isize,
    )
}

fn sample_bilinear_white_in_region(
    source: &GrayImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> u8 {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let sample = |sx: isize, sy: isize| -> f64 {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            255.0
        } else {
            f64::from(source.get(sx as usize, sy as usize))
        }
    };
    let top_row = sample(x0, y0) * (1.0 - fx) + sample(x0 + 1, y0) * fx;
    let bottom_row = sample(x0, y0 + 1) * (1.0 - fx) + sample(x0 + 1, y0 + 1) * fx;
    (top_row * (1.0 - fy) + bottom_row * fy)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[cfg(test)]
pub(in crate::engine::render) fn render_affine_rgb(
    source: &RgbImage,
    width: usize,
    height: usize,
    inverse: Affine,
) -> RgbImage {
    render_affine_rgb_in_region(
        source,
        width,
        height,
        inverse,
        Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
    )
}

pub(in crate::engine::render) fn render_affine_rgb_in_region(
    source: &RgbImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
) -> RgbImage {
    let mut output = RgbImage::new(width, height, [255; 3]);
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        output
            .data_mut()
            .par_chunks_mut(width * 3)
            .enumerate()
            .for_each(|(y, row)| {
                let source_y = y as isize + translate_y;
                if source_y < top || source_y >= bottom {
                    return;
                }
                for (x, target) in row.chunks_exact_mut(3).enumerate() {
                    let source_x = x as isize + translate_x;
                    if source_x >= left && source_x < right {
                        target.copy_from_slice(&source.get(source_x as usize, source_y as usize));
                    }
                }
            });
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.width() * 3;
    output
        .data_mut()
        .par_chunks_mut(width * 3)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            for (x, target) in row.chunks_exact_mut(3).enumerate() {
                let interior = x >= interior_start && x < interior_end;
                let mut sum = [0u32; 3];
                for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                    if interior {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column * 3;
                        let top_px = &source_data[base..base + 6];
                        let bottom_px =
                            &source_data[base + source_stride..base + source_stride + 6];
                        for (channel, total) in sum.iter_mut().enumerate() {
                            let top_value = f32::from(top_px[channel])
                                + (f32::from(top_px[channel + 3]) - f32::from(top_px[channel]))
                                    * fraction_x;
                            let bottom_value = f32::from(bottom_px[channel])
                                + (f32::from(bottom_px[channel + 3])
                                    - f32::from(bottom_px[channel]))
                                    * fraction_x;
                            *total +=
                                (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32;
                        }
                    } else {
                        let sample = sample_bilinear_rgb_white_in_region(
                            source, *sample_x, *sample_y, left, right, top, bottom,
                        );
                        for (channel, total) in sum.iter_mut().enumerate() {
                            *total += u32::from(sample[channel]);
                        }
                    }
                    *sample_x += step_x;
                    *sample_y += step_y;
                }
                for (value, total) in target.iter_mut().zip(sum) {
                    *value = (total / taps as u32) as u8;
                }
            }
        });
    output
}

pub(in crate::engine::render) fn sample_bilinear_rgb_white(
    source: &RgbImage,
    x: f64,
    y: f64,
) -> [u8; 3] {
    sample_bilinear_rgb_white_in_region(
        source,
        x,
        y,
        0,
        source.width() as isize,
        0,
        source.height() as isize,
    )
}

fn sample_bilinear_rgb_white_in_region(
    source: &RgbImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> [u8; 3] {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let sample = |sx: isize, sy: isize| -> [u8; 3] {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            [255; 3]
        } else {
            source.get(sx as usize, sy as usize)
        }
    };
    let samples = [
        sample(x0, y0),
        sample(x0 + 1, y0),
        sample(x0, y0 + 1),
        sample(x0 + 1, y0 + 1),
    ];
    let mut output = [0u8; 3];
    for (channel, target) in output.iter_mut().enumerate() {
        let top_val =
            f64::from(samples[0][channel]) * (1.0 - fx) + f64::from(samples[1][channel]) * fx;
        let bottom_val =
            f64::from(samples[2][channel]) * (1.0 - fx) + f64::from(samples[3][channel]) * fx;
        *target = (top_val * (1.0 - fy) + bottom_val * fy)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_two_pass_render_source_gray(
        source: &GrayImage,
        render_plan: &ComposedRenderPlan,
        width: usize,
        height: usize,
    ) -> GrayImage {
        let mut gray = render_affine_plane(source, render_plan, width, height);
        let beyond = render_affine_plane(
            &GrayImage::new(source.width(), source.height(), 0),
            render_plan,
            width,
            height,
        );
        let paper_shortfall = u16::from(255 - paper_reference(source));
        for (value, &outside) in gray.data_mut().iter_mut().zip(beyond.data()) {
            *value =
                value.saturating_sub(((u16::from(outside) * paper_shortfall + 127) / 255) as u8);
        }
        gray
    }

    fn seeded_gray(width: usize, height: usize, base: u8, span: u8, mut state: u64) -> GrayImage {
        let mut image = GrayImage::new(width, height, base);
        for y in 0..height {
            for x in 0..width {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let delta = ((state >> 32) % u64::from(span.max(1))) as u8;
                image.set(x, y, base.saturating_sub(delta));
            }
        }
        image
    }

    #[test]
    fn single_pass_render_source_gray_is_bit_exact_to_two_pass_affine() {
        let shaded_source = seeded_gray(48, 36, 212, 160, 0x534f_5552_4345_4752);
        let mut white_paper_source = GrayImage::new(48, 36, 255);
        for y in 4..32 {
            for x in 6..42 {
                if (x * 7 + y * 11) % 5 == 0 {
                    white_paper_source.set(x, y, 40 + ((x * 13 + y * 3) % 120) as u8);
                }
            }
        }
        assert!(paper_reference(&shaded_source) < 255);
        assert_eq!(paper_reference(&white_paper_source), 255);

        let full_region = Rect::new(0.0, 0.0, 48.0, 36.0);
        let sub_region = Rect::new(6.0, 4.0, 34.0, 26.0);
        let empty_region = Rect::new(10.0, 10.0, 0.0, 0.0);

        let rotate = Affine::translation(-24.0, -18.0)
            .then(Affine::rotation_radians(3.7_f64.to_radians()))
            .then(Affine::translation(24.0, 18.0));
        let rotate_inv = rotate.inverse().expect("rotation is invertible");
        let skew = Affine {
            matrix: [[1.03, 0.045, -1.7], [-0.032, 0.97, 1.3], [0.0, 0.0, 1.0]],
        };
        let skew_inv = skew.inverse().expect("skew is invertible");
        let downscale = Affine::scaling(0.73, 0.68);
        let downscale_inv = downscale.inverse().expect("scale is invertible");

        let cases: &[(&str, Rect, Affine, Affine, Rect, usize, usize)] = &[
            (
                "identity",
                full_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                full_region,
                48,
                36,
            ),
            (
                "integer_translation_with_outside_border",
                sub_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                Rect::new(-5.0, -4.0, 44.0, 34.0),
                44,
                34,
            ),
            (
                "rotated_and_overscanned",
                sub_region,
                rotate,
                rotate_inv,
                Rect::new(-6.0, -5.0, 48.0, 38.0),
                48,
                38,
            ),
            (
                "skewed_full_region",
                full_region,
                skew,
                skew_inv,
                Rect::new(-4.0, -3.0, 56.0, 44.0),
                56,
                44,
            ),
            (
                "scaled_sub_region",
                sub_region,
                downscale,
                downscale_inv,
                Rect::new(-3.0, -2.0, 36.0, 28.0),
                36,
                28,
            ),
            (
                "empty_region_all_outside",
                empty_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                Rect::new(0.0, 0.0, 12.0, 10.0),
                12,
                10,
            ),
        ];

        for (source_name, source) in [
            ("shaded", &shaded_source),
            ("white_paper", &white_paper_source),
        ] {
            for &(case_name, region, forward, inverse, output_rect, width, height) in cases {
                let plan = ComposedRenderPlan::new(
                    region,
                    forward,
                    inverse,
                    None,
                    width,
                    height,
                    output_rect,
                );
                let actual = render_source_gray(source, &plan, width, height);
                let expected = reference_two_pass_render_source_gray(source, &plan, width, height);
                assert_eq!(
                    actual.data(),
                    expected.data(),
                    "mismatch on {source_name}/{case_name}"
                );
            }
        }
    }
}
