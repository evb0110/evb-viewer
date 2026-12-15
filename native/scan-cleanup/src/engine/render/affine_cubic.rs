use super::*;

/// Catmull-Rom (`a = -0.5`) weights for the four taps around a sample whose
/// fractional offset past its second tap is `t`.
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ]
}

/// Near the native grid, averaging four bilinear samples blurs even an
/// infinitesimal rotation. Interpolate once at each output pixel's centre,
/// limiting the negative lobes to the central four samples' range so that a
/// thin dark stroke cannot produce a bright halo on the paper beside it.
/// Enlarged B&W uses the original unbounded kernel before thresholding.
#[derive(Clone, Copy)]
enum CubicSampling {
    Continuous,
    Bilevel { paper: u8 },
}

impl CubicSampling {
    fn paper(self) -> u8 {
        match self {
            Self::Continuous => 255,
            Self::Bilevel { paper } => paper,
        }
    }
}

pub(super) struct CubicSampler {
    width: usize,
    height: usize,
    inverse: Affine,
    leaf: Rect,
    sampling: CubicSampling,
}

impl CubicSampler {
    pub(super) fn continuous(
        plan: &ComposedRenderPlan,
        mode: OutputMode,
        inverse: Affine,
    ) -> Option<Self> {
        // Keep exact integer crops and the low-pass filter for substantial
        // reductions. B&W and Mixed use their own threshold-sensitive planes.
        (matches!(mode, OutputMode::Grayscale | OutputMode::Color)
            && !plan.is_enlarged()
            && integer_translation(inverse).is_none()
            && !needs_minification_filter(inverse))
        .then(|| Self {
            width: plan.output_width(),
            height: plan.output_height(),
            inverse,
            leaf: plan.region(),
            sampling: CubicSampling::Continuous,
        })
    }

    pub(super) fn gray(&self, source: &GrayImage) -> GrayImage {
        let mut output = GrayImage::new(self.width, self.height, self.sampling.paper());
        self.render::<1>(
            source.data(),
            source.width(),
            source.height(),
            source.stride(),
            output.data_mut(),
        );
        output
    }

    pub(super) fn rgb(&self, source: &RgbImage) -> RgbImage {
        let mut output = RgbImage::new(self.width, self.height, [255; 3]);
        self.render::<3>(
            source.data(),
            source.width(),
            source.height(),
            source.width(),
            output.data_mut(),
        );
        output
    }

    fn render<const CHANNELS: usize>(
        &self,
        data: &[u8],
        source_width: usize,
        source_height: usize,
        stride: usize,
        output: &mut [u8],
    ) {
        let Self {
            inverse,
            leaf,
            width,
            sampling,
            ..
        } = *self;
        let pixels = data.as_chunks::<CHANNELS>().0;
        let source_width = source_width as isize;
        let source_height = source_height as isize;
        let left = (leaf.x.floor() as isize).clamp(0, source_width);
        let right = (leaf.right().ceil() as isize).clamp(left, source_width);
        let top = (leaf.y.floor() as isize).clamp(0, source_height);
        let bottom = (leaf.bottom().ceil() as isize).clamp(top, source_height);
        if width == 0 || left >= right || top >= bottom {
            return;
        }
        // Outside a continuous leaf is white. The enlarged threshold input
        // repeats its own edge at a split and reads paper beyond the raster.
        let tap = |index: isize, first: isize, end: isize, limit: isize| match sampling {
            CubicSampling::Continuous => (first..end).contains(&index).then_some(index as usize),
            CubicSampling::Bilevel { .. } => (0..limit)
                .contains(&index)
                .then(|| index.clamp(first, end - 1) as usize),
        };
        let matrix = inverse.matrix;
        let output = output.as_chunks_mut::<CHANNELS>().0;
        output
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                let center_y = y as f64 + 0.5;
                for (x, target) in row.iter_mut().enumerate() {
                    let center_x = x as f64 + 0.5;
                    let position_x =
                        matrix[0][0] * center_x + matrix[0][1] * center_y + matrix[0][2] - 0.5;
                    let position_y =
                        matrix[1][0] * center_x + matrix[1][1] * center_y + matrix[1][2] - 0.5;
                    if !position_x.is_finite() || !position_y.is_finite() {
                        continue;
                    }
                    let base_x = position_x.floor();
                    let base_y = position_y.floor();
                    let first_x = base_x as isize - 1;
                    let first_y = base_y as isize - 1;
                    let interior = first_x >= left
                        && first_x + 3 < right
                        && first_y >= top
                        && first_y + 3 < bottom;
                    let border: [[[u8; CHANNELS]; 4]; 4];
                    let taps: [&[[u8; CHANNELS]; 4]; 4] = if interior {
                        let origin = first_y as usize * stride + first_x as usize;
                        std::array::from_fn(|line| {
                            let start = origin + line * stride;
                            pixels[start..].first_chunk().unwrap()
                        })
                    } else {
                        border = std::array::from_fn(|line| {
                            let sy = tap(first_y + line as isize, top, bottom, source_height);
                            std::array::from_fn(|column| {
                                let sx = tap(first_x + column as isize, left, right, source_width);
                                match (sx, sy) {
                                    (Some(x), Some(y)) => pixels[y * stride + x],
                                    _ => [sampling.paper(); CHANNELS],
                                }
                            })
                        });
                        border.each_ref()
                    };
                    if matches!(sampling, CubicSampling::Continuous)
                        && taps[1][1] == taps[1][2]
                        && taps[1][1] == taps[2][1]
                        && taps[1][1] == taps[2][2]
                    {
                        *target = taps[1][1];
                        continue;
                    }
                    let weights_x = catmull_rom_weights((position_x - base_x) as f32);
                    let weights_y = catmull_rom_weights((position_y - base_y) as f32);
                    for (channel, target) in target.iter_mut().enumerate() {
                        let mut value = 0.0f32;
                        for (row, weight_y) in taps.iter().zip(weights_y) {
                            let horizontal = weights_x[0] * f32::from(row[0][channel])
                                + weights_x[1] * f32::from(row[1][channel])
                                + weights_x[2] * f32::from(row[2][channel])
                                + weights_x[3] * f32::from(row[3][channel]);
                            value += weight_y * horizontal;
                        }
                        let rounded = (value + 0.5) as u8;
                        *target = match sampling {
                            CubicSampling::Continuous => {
                                let a = taps[1][1][channel];
                                let b = taps[1][2][channel];
                                let c = taps[2][1][channel];
                                let d = taps[2][2][channel];
                                rounded.clamp(a.min(b).min(c).min(d), a.max(b).max(c).max(d))
                            }
                            CubicSampling::Bilevel { .. } => rounded,
                        };
                    }
                }
            });
    }
}

pub(super) fn render_affine_gray_bicubic(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    leaf: Rect,
    outside_fill: u8,
) -> GrayImage {
    CubicSampler {
        width,
        height,
        inverse,
        leaf,
        sampling: CubicSampling::Bilevel {
            paper: outside_fill,
        },
    }
    .gray(source)
}
