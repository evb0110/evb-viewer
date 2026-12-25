use crate::parallel::{self, prelude::*};
use crate::{
    morphology::{dilate_gray, reconstruct_gray},
    BinaryImage, GrayImage, RgbImage,
};

const X_TERMS: usize = 8;
const Y_TERMS: usize = 5;
const SURFACE_TERMS: usize = X_TERMS * Y_TERMS;
const MIN_PAPER_BACKGROUND_LUMINANCE: f64 = 128.0;
const MIN_PAPER_LIKE_COVERAGE: f64 = 0.18;
const PAPER_MODEL_TOLERANCE: f64 = 18.0;
const CONSERVATIVE_LEVELS_BLEND: f64 = 0.2;
const LAYOUT_WHITE_TARGET: f64 = 240.0;
const MIN_MATERIAL_SHOULDER_COVERAGE_DENOMINATOR: usize = 32;
// A normalized paper estimate is the display white point. Keeping headroom at
// 240 made every grayscale fallback visibly sit inside a gray rectangle on the
// PDF's white canvas. Robust fitting and the conservative color path handle
// model uncertainty; paper itself must not be redefined as gray.
const PAPER_WHITE_TARGET: f64 = 255.0;

#[derive(Clone, Debug)]
enum BackgroundModel {
    Surface(Vec<f64>),
    Reconstruction { image: GrayImage, floor: f64 },
}

#[derive(Clone, Debug)]
pub struct ReusableIlluminationModel {
    background: BackgroundModel,
    color_policy: ReusableColorPolicy,
}

#[derive(Clone, Copy, Debug)]
enum ReusableColorPolicy {
    Background,
    Conservative { low: f64, high: f64 },
    Unchanged,
}

#[derive(Clone, Copy, Debug)]
struct SurfaceDiagnostics {
    accepted_samples: usize,
    median_absolute_residual: f64,
    p90_absolute_residual: f64,
    minimum: f64,
    maximum: f64,
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SurfaceFit {
    pub coefficients: Vec<f64>,
    pub mask: Vec<bool>,
}

pub struct IlluminationPreparation {
    small: GrayImage,
    candidate: GrayImage,
    surface_basis: SurfaceBasis,
}

struct SurfaceBasis {
    x: Vec<[f64; X_TERMS]>,
    y: Vec<[f64; Y_TERMS]>,
}

impl SurfaceBasis {
    fn new(width: usize, height: usize) -> Self {
        Self {
            x: precompute_chebyshev::<X_TERMS>(width),
            y: precompute_chebyshev::<Y_TERMS>(height),
        }
    }
}

pub fn normalize_illumination(source: &GrayImage, dpi: f64) -> GrayImage {
    normalize_illumination_with_masks(source, dpi, None, None, None)
}

/// `model_exclusion_mask` may be deliberately coarse because it only removes
/// samples from the paper fit. Semantic tone is restored from the
/// illumination-corrected raster; only true photo regions may restore raw
/// source tone.
pub fn normalize_illumination_with_masks(
    source: &GrayImage,
    _dpi: f64,
    model_exclusion_mask: Option<&BinaryImage>,
    semantic_preservation_alpha: Option<&GrayImage>,
    photo_preservation_alpha: Option<&GrayImage>,
) -> GrayImage {
    let model_exclusion_mask = non_empty_binary(model_exclusion_mask);
    let semantic_preservation_alpha = non_empty_gray(semantic_preservation_alpha);
    let photo_preservation_alpha = non_empty_gray(photo_preservation_alpha);
    let paper_model = paper_background_model(prepare_illumination(source), model_exclusion_mask);
    let mut normalized = normalize_with_model(source, &paper_model);
    let semantic_lut = semantic_preservation_alpha.map(|_| semantic_gain_lut(source));
    calibrate_paper_field(&mut normalized, None, model_exclusion_mask, None);
    if let (Some(alpha), Some(lut)) = (semantic_preservation_alpha, semantic_lut.as_ref()) {
        // Semantic tone uses an exclusion-aware corrected endpoint while
        // ordinary paper keeps the reconstruction model that removes local
        // scanner clouds. Raw source remains photo-only.
        blend_preserved_luminance(source, Some(lut), &mut normalized, alpha);
    }
    if let Some(alpha) = photo_preservation_alpha {
        blend_preserved_luminance(source, None, &mut normalized, alpha);
    }
    normalized
}

pub fn normalize_illumination_rgb(luminance: &GrayImage, source: &RgbImage, _dpi: f64) -> RgbImage {
    normalize_illumination_rgb_with_masks(luminance, source, None, None, None)
}

fn non_empty_binary(mask: Option<&BinaryImage>) -> Option<&BinaryImage> {
    mask.filter(|mask| mask.width() > 0 && mask.height() > 0)
}

fn non_empty_gray(image: Option<&GrayImage>) -> Option<&GrayImage> {
    image.filter(|image| {
        image.width() > 0 && image.height() > 0 && image.data().iter().any(|&v| v != 0)
    })
}

pub fn normalize_illumination_rgb_with_masks(
    luminance: &GrayImage,
    source: &RgbImage,
    model_exclusion_mask: Option<&BinaryImage>,
    semantic_preservation_alpha: Option<&GrayImage>,
    photo_preservation_alpha: Option<&GrayImage>,
) -> RgbImage {
    let model_exclusion_mask = non_empty_binary(model_exclusion_mask);
    let semantic_preservation_alpha = non_empty_gray(semantic_preservation_alpha);
    let photo_preservation_alpha = non_empty_gray(photo_preservation_alpha);
    let IlluminationPreparation {
        small,
        candidate,
        surface_basis,
    } = prepare_illumination(luminance);
    let paper_model =
        paper_background_model_parts(&small, candidate, &surface_basis, model_exclusion_mask);
    let source_median = median_luminance(luminance);
    let paper_is_plausible = source_median >= MIN_PAPER_BACKGROUND_LUMINANCE as u8
        && paper_background_plausible_from_sample(&small, &paper_model, Some(&surface_basis));
    let mut normalized = if paper_is_plausible {
        normalize_rgb_with_model(source, &paper_model)
    } else {
        conservative_luminance_levels(luminance, source)
    };
    let semantic_lut = semantic_preservation_alpha.map(|_| semantic_gain_lut(luminance));
    // A full-bleed photograph or colored cover has no paper field to white
    // balance. Treating its spatially dominant color as paper turns dark art
    // into a pale, noisy rectangle. Mixed output still calibrates outside its
    // explicit picture mask; an unmasked Color page is calibrated only after
    // the background model establishes that paper is actually plausible.
    if paper_is_plausible
        || source_median >= MIN_PAPER_BACKGROUND_LUMINANCE as u8
        || model_exclusion_mask.is_some()
    {
        calibrate_rgb_paper_field_from_model(
            luminance,
            &paper_model,
            &mut normalized,
            model_exclusion_mask,
        );
    }
    if let (Some(alpha), Some(lut)) = (semantic_preservation_alpha, semantic_lut.as_ref()) {
        blend_preserved_color(source, Some(lut), &mut normalized, alpha);
    }
    if let Some(alpha) = photo_preservation_alpha {
        blend_preserved_color(source, None, &mut normalized, alpha);
    }
    normalized
}

fn median_luminance(source: &GrayImage) -> u8 {
    let visible_pixels = (source.width() as u64).saturating_mul(source.height() as u64);
    if visible_pixels == 0 {
        return 255;
    }
    let histogram = source.histogram();
    let target = visible_pixels.saturating_sub(1) / 2;
    let mut cumulative = 0u64;
    histogram
        .iter()
        .position(|&count| {
            cumulative += count;
            cumulative > target
        })
        .unwrap_or(255) as u8
}

/// The tone curve for a page with light print on a dark ground, such as a
/// plain cloth cover. Dividing by such a ground would turn it and the print
/// into the same white. `None` for every page that may be paper, also a dimly
/// photographed one, whose print is darker than its ground.
pub fn light_print_levels(source: &GrayImage) -> Option<[u8; 256]> {
    const MARK_CONTRAST: usize = 40;
    let median = median_luminance(source);
    if f64::from(median) >= MIN_PAPER_BACKGROUND_LUMINANCE {
        return None;
    }
    let histogram = source.histogram();
    let ground = usize::from(median);
    let lighter: u64 = histogram[ground + MARK_CONTRAST..].iter().sum();
    let darker: u64 = histogram[..(ground + 1).saturating_sub(MARK_CONTRAST)]
        .iter()
        .sum();
    let pixels = (source.width() as u64).saturating_mul(source.height() as u64);
    if lighter <= pixels / 1_000 || lighter / 4 <= darker {
        return None;
    }
    let levels = conservative_levels(source);
    Some(std::array::from_fn(|value| {
        levels.map_or(value as u8, |(low, high)| {
            conservative_luminance(value as f64, low, high).round() as u8
        })
    }))
}

pub fn apply_luminance_levels(source: &GrayImage, levels: &[u8; 256]) -> GrayImage {
    let mut output = source.clone();
    for value in output.data_mut() {
        *value = levels[usize::from(*value)];
    }
    output
}

/// Normalize the luminance and RGB views with one fitted paper model. Mixed
/// cleanup consumes both views of the same source raster; fitting the identical
/// model once avoids paying twice for preparation.
///
/// Calibration follows the color-page paper gate: when no exclusion mask is
/// given and the source median luminance is below `MIN_PAPER_BACKGROUND_LUMINANCE`
/// (dark full-bleed cover), paper-field calibration is skipped on both outputs.
pub fn normalize_illumination_pair_with_masks(
    luminance: &GrayImage,
    source: &RgbImage,
    model_exclusion_mask: Option<&BinaryImage>,
    semantic_preservation_alpha: Option<&GrayImage>,
    photo_preservation_alpha: Option<&GrayImage>,
) -> (GrayImage, RgbImage) {
    let model_exclusion_mask = non_empty_binary(model_exclusion_mask);
    let semantic_preservation_alpha = non_empty_gray(semantic_preservation_alpha);
    let photo_preservation_alpha = non_empty_gray(photo_preservation_alpha);
    let IlluminationPreparation {
        small,
        candidate,
        surface_basis,
    } = prepare_illumination(luminance);
    let paper_model =
        paper_background_model_parts(&small, candidate, &surface_basis, model_exclusion_mask);
    let color_page_has_paper = model_exclusion_mask.is_some()
        || median_luminance(luminance) >= MIN_PAPER_BACKGROUND_LUMINANCE as u8;
    let use_background_for_color = color_page_has_paper
        && paper_background_plausible_from_sample(&small, &paper_model, Some(&surface_basis));
    let (mut normalized_luminance, mut normalized_color) = parallel::join(
        || normalize_with_model(luminance, &paper_model),
        || {
            if use_background_for_color {
                normalize_rgb_with_model(source, &paper_model)
            } else {
                conservative_luminance_levels(luminance, source)
            }
        },
    );
    let semantic_lut = semantic_preservation_alpha.map(|_| semantic_gain_lut(luminance));
    if color_page_has_paper {
        calibrate_paper_field(
            &mut normalized_luminance,
            Some(&mut normalized_color),
            model_exclusion_mask,
            None,
        );
    }
    if let (Some(alpha), Some(lut)) = (semantic_preservation_alpha, semantic_lut.as_ref()) {
        blend_preserved_luminance(luminance, Some(lut), &mut normalized_luminance, alpha);
        blend_preserved_color(source, Some(lut), &mut normalized_color, alpha);
    }
    if let Some(alpha) = photo_preservation_alpha {
        blend_preserved_luminance(luminance, None, &mut normalized_luminance, alpha);
        blend_preserved_color(source, None, &mut normalized_color, alpha);
    }
    (normalized_luminance, normalized_color)
}

struct PreservationAlphaLookup {
    x_samples: Vec<(usize, usize, f64)>,
    row_nonzero: Vec<bool>,
}

impl PreservationAlphaLookup {
    fn new(width: usize, alpha: &GrayImage) -> Option<Self> {
        let alpha_width = alpha.width();
        let alpha_height = alpha.height();
        if width == 0 || alpha_width == 0 || alpha_height == 0 {
            return None;
        }
        let row_nonzero: Vec<bool> = (0..alpha_height)
            .map(|y| alpha.row(y).iter().any(|&value| value != 0))
            .collect();
        if !row_nonzero.iter().any(|&nonzero| nonzero) {
            return None;
        }
        let max_alpha_x = alpha_width - 1;
        let x_samples = (0..width)
            .map(|x| {
                let source_x = source_coordinate(x, width, alpha_width);
                let x0 = source_x.floor().clamp(0.0, max_alpha_x as f64) as usize;
                let x1 = (x0 + 1).min(max_alpha_x);
                let fx = source_x - x0 as f64;
                (x0, x1, fx)
            })
            .collect();
        Some(Self {
            x_samples,
            row_nonzero,
        })
    }
}

#[inline(always)]
fn sample_preservation_weight(
    top_alpha_row: &[u8],
    bottom_alpha_row: &[u8],
    x0: usize,
    x1: usize,
    fx: f64,
    inv_fy: f64,
    fy: f64,
) -> f64 {
    let a00 = top_alpha_row[x0];
    let a10 = top_alpha_row[x1];
    let a01 = bottom_alpha_row[x0];
    let a11 = bottom_alpha_row[x1];
    if (a00 | a10 | a01 | a11) == 0 {
        return 0.0;
    }
    let top = f64::from(a00) * (1.0 - fx) + f64::from(a10) * fx;
    let bottom = f64::from(a01) * (1.0 - fx) + f64::from(a11) * fx;
    (top * inv_fy + bottom * fy) / 255.0
}

fn blend_preserved_luminance(
    source: &GrayImage,
    source_lut: Option<&[u8; 256]>,
    normalized: &mut GrayImage,
    alpha: &GrayImage,
) {
    let width = normalized.width();
    let height = normalized.height();
    if width == 0 || height == 0 {
        return;
    }
    let Some(lookup) = PreservationAlphaLookup::new(width, alpha) else {
        return;
    };
    let alpha_height = alpha.height();
    let max_alpha_y = alpha_height - 1;
    normalized
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let source_y = source_coordinate(y, height, alpha_height);
            let y0 = source_y.floor().clamp(0.0, max_alpha_y as f64) as usize;
            let y1 = (y0 + 1).min(max_alpha_y);
            if !lookup.row_nonzero[y0] && !lookup.row_nonzero[y1] {
                return;
            }
            let fy = source_y - y0 as f64;
            let inv_fy = 1.0 - fy;
            let top_alpha_row = alpha.row(y0);
            let bottom_alpha_row = alpha.row(y1);
            let source_row = source.row(y);
            for ((target, &raw_source), &(x0, x1, fx)) in
                row.iter_mut().zip(source_row).zip(&lookup.x_samples)
            {
                let weight = sample_preservation_weight(
                    top_alpha_row,
                    bottom_alpha_row,
                    x0,
                    x1,
                    fx,
                    inv_fy,
                    fy,
                );
                if weight == 0.0 {
                    continue;
                }
                let source_value =
                    source_lut.map_or(raw_source, |lut| lut[usize::from(raw_source)]);
                *target = (f64::from(*target) * (1.0 - weight) + f64::from(source_value) * weight)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        });
}

fn blend_preserved_color(
    source: &RgbImage,
    source_lut: Option<&[u8; 256]>,
    normalized: &mut RgbImage,
    alpha: &GrayImage,
) {
    let width = normalized.width();
    let height = normalized.height();
    if width == 0 || height == 0 {
        return;
    }
    let Some(lookup) = PreservationAlphaLookup::new(width, alpha) else {
        return;
    };
    let alpha_height = alpha.height();
    let max_alpha_y = alpha_height - 1;
    normalized
        .data_mut()
        .par_chunks_mut(width * 3)
        .enumerate()
        .for_each(|(y, row)| {
            let source_y = source_coordinate(y, height, alpha_height);
            let y0 = source_y.floor().clamp(0.0, max_alpha_y as f64) as usize;
            let y1 = (y0 + 1).min(max_alpha_y);
            if !lookup.row_nonzero[y0] && !lookup.row_nonzero[y1] {
                return;
            }
            let fy = source_y - y0 as f64;
            let inv_fy = 1.0 - fy;
            let top_alpha_row = alpha.row(y0);
            let bottom_alpha_row = alpha.row(y1);
            for (x, (target, &(x0, x1, fx))) in
                row.chunks_exact_mut(3).zip(&lookup.x_samples).enumerate()
            {
                let weight = sample_preservation_weight(
                    top_alpha_row,
                    bottom_alpha_row,
                    x0,
                    x1,
                    fx,
                    inv_fy,
                    fy,
                );
                if weight == 0.0 {
                    continue;
                }
                let inv_weight = 1.0 - weight;
                let source_pixel = source.get(x, y);
                for channel in 0..3 {
                    let s = source_lut.map_or(source_pixel[channel], |lut| {
                        lut[usize::from(source_pixel[channel])]
                    });
                    target[channel] = (f64::from(target[channel]) * inv_weight
                        + f64::from(s) * weight)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
        });
}

#[cfg(test)]
fn background_model(source: &GrayImage, picture_mask: Option<&BinaryImage>) -> BackgroundModel {
    let IlluminationPreparation {
        small,
        candidate,
        surface_basis,
    } = prepare_illumination(source);
    background_model_parts(&small, candidate, &surface_basis, picture_mask)
}

fn background_model_parts(
    small: &GrayImage,
    candidate: GrayImage,
    surface_basis: &SurfaceBasis,
    picture_mask: Option<&BinaryImage>,
) -> BackgroundModel {
    match fit_masked_surface_with_basis(small, &candidate, picture_mask, surface_basis) {
        Some(fit) => {
            select_background_model(small, candidate, surface_basis, fit, picture_mask.is_none())
        }
        None if picture_mask.is_none() => reconstruction_fallback(candidate),
        None => constant_surface_fallback(&candidate),
    }
}

/// Builds the spatial paper endpoint. Semantic content uses the separate
/// robust multiplicative endpoint below: fitting a high-order surface from the
/// narrow remainder around a large map is underconstrained.
fn paper_background_model(
    preparation: IlluminationPreparation,
    model_exclusion_mask: Option<&BinaryImage>,
) -> BackgroundModel {
    paper_background_model_parts(
        &preparation.small,
        preparation.candidate,
        &preparation.surface_basis,
        model_exclusion_mask,
    )
}

fn paper_background_model_parts(
    small: &GrayImage,
    candidate: GrayImage,
    surface_basis: &SurfaceBasis,
    model_exclusion_mask: Option<&BinaryImage>,
) -> BackgroundModel {
    let model_exclusion_mask =
        model_exclusion_mask.filter(|mask| mask.width() > 0 && mask.height() > 0);
    let protect_content_structure = model_exclusion_mask.is_some_and(|mask| mask.count_black() > 0);
    let surface_model_exclusion = model_exclusion_mask.filter(|mask| {
        mask.count_black() as f64 / (mask.width().saturating_mul(mask.height()).max(1) as f64)
            < 0.60
    });
    let paper_reference =
        robust_image_percentile(&candidate, 0.95).max(MIN_PAPER_BACKGROUND_LUMINANCE);
    let surface_exclusion = surface_model_exclusion.and_then(|picture_mask| {
        let exclusion = BinaryImage::from_fn_parallel(small.width(), small.height(), |x, y| {
            let picture_x = if small.width() <= 1 {
                0
            } else {
                x * picture_mask.width().saturating_sub(1) / (small.width() - 1)
            };
            let picture_y = if small.height() <= 1 {
                0
            } else {
                y * picture_mask.height().saturating_sub(1) / (small.height() - 1)
            };
            picture_mask.get(picture_x, picture_y)
                && f64::from(small.get(x, y)) + 18.0
                    < paper_reference.max(f64::from(candidate.get(x, y)))
        });
        (exclusion.count_black() > 0).then_some(exclusion)
    });
    let paper_fit =
        fit_masked_surface_with_basis(small, &candidate, surface_exclusion.as_ref(), surface_basis);
    match paper_fit {
        Some(fit) => select_background_model(
            small,
            candidate,
            surface_basis,
            fit,
            !protect_content_structure,
        ),
        None if !protect_content_structure => reconstruction_fallback(candidate),
        None => constant_surface_fallback(&candidate),
    }
}

pub fn reusable_illumination_model(source: &GrayImage) -> ReusableIlluminationModel {
    let IlluminationPreparation {
        small,
        candidate,
        surface_basis,
    } = prepare_illumination(source);
    let background = background_model_parts(&small, candidate, &surface_basis, None);
    let color_policy = if median_luminance(source) >= MIN_PAPER_BACKGROUND_LUMINANCE as u8
        && paper_background_plausible_from_sample(&small, &background, Some(&surface_basis))
    {
        ReusableColorPolicy::Background
    } else {
        conservative_levels(source).map_or(ReusableColorPolicy::Unchanged, |(low, high)| {
            ReusableColorPolicy::Conservative { low, high }
        })
    };
    ReusableIlluminationModel {
        background,
        color_policy,
    }
}

pub fn normalize_region_with_reusable_model<F>(
    source: &GrayImage,
    model: &ReusableIlluminationModel,
    normalized_coordinate: F,
) -> GrayImage
where
    F: Fn(usize, usize) -> (f64, f64) + Sync,
{
    let mut normalized = GrayImage::new(source.width(), source.height(), 255);
    if source.width() == 0 || source.height() == 0 {
        return normalized;
    }
    normalized
        .data_mut()
        .par_chunks_mut(source.width())
        .enumerate()
        .for_each(|(y, output_row)| {
            for (x, target) in output_row.iter_mut().enumerate() {
                let (u, v) = normalized_coordinate(x, y);
                let background = reusable_background_at(&model.background, u, v);
                *target = (f64::from(source.get(x, y)) * PAPER_WHITE_TARGET / background)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        });
    normalized
}

pub fn normalize_rgb_region_with_reusable_model<F>(
    luminance: &GrayImage,
    source: &RgbImage,
    model: &ReusableIlluminationModel,
    normalized_coordinate: F,
) -> RgbImage
where
    F: Fn(usize, usize) -> (f64, f64) + Sync,
{
    let mut normalized = source.clone();
    if source.width() == 0
        || source.height() == 0
        || matches!(model.color_policy, ReusableColorPolicy::Unchanged)
    {
        return normalized;
    }
    normalized
        .data_mut()
        .par_chunks_mut(source.width() * 3)
        .enumerate()
        .for_each(|(y, output_row)| {
            for (x, target) in output_row.chunks_exact_mut(3).enumerate() {
                let source_pixel = source.get(x, y);
                let pixel = match model.color_policy {
                    ReusableColorPolicy::Background => {
                        let (u, v) = normalized_coordinate(x, y);
                        let factor =
                            PAPER_WHITE_TARGET / reusable_background_at(&model.background, u, v);
                        scale_rgb_pixel(source_pixel, factor)
                    }
                    ReusableColorPolicy::Conservative { low, high } => conservative_rgb_pixel(
                        source_pixel,
                        f64::from(luminance.get(x, y)),
                        low,
                        high,
                    ),
                    ReusableColorPolicy::Unchanged => source_pixel,
                };
                target.copy_from_slice(&pixel);
            }
        });
    normalized
}

#[inline]
fn scale_rgb_pixel(source_pixel: [u8; 3], factor: f64) -> [u8; 3] {
    [
        (f64::from(source_pixel[0]) * factor)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(source_pixel[1]) * factor)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(source_pixel[2]) * factor)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

/// The range a conservative stretch works on, or `None` when it would not help.
fn conservative_levels(luminance: &GrayImage) -> Option<(f64, f64)> {
    let low = robust_image_percentile(luminance, 0.02);
    let high = robust_image_percentile(luminance, 0.98);
    (high - low >= 48.0 && (low > 12.0 || high < 243.0)).then_some((low, high))
}

#[inline]
fn conservative_luminance(luminance: f64, low: f64, high: f64) -> f64 {
    let stretched = (12.0 + (luminance - low) * 231.0 / (high - low)).clamp(0.0, 255.0);
    (luminance * (1.0 - CONSERVATIVE_LEVELS_BLEND) + stretched * CONSERVATIVE_LEVELS_BLEND)
        .clamp(0.0, 255.0)
}

#[inline]
fn conservative_rgb_pixel(
    source_pixel: [u8; 3],
    source_luminance: f64,
    low: f64,
    high: f64,
) -> [u8; 3] {
    if source_luminance <= f64::EPSILON {
        return source_pixel;
    }
    let target_luminance = conservative_luminance(source_luminance, low, high);
    let maximum_channel = f64::from(*source_pixel.iter().max().unwrap_or(&0));
    if maximum_channel <= f64::EPSILON {
        return source_pixel;
    }
    let scale = (target_luminance / source_luminance).min(255.0 / maximum_channel);
    scale_rgb_pixel(source_pixel, scale)
}

fn reusable_background_at(model: &BackgroundModel, u: f64, v: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    match model {
        BackgroundModel::Surface(coefficients) => {
            let x_basis = chebyshev_basis::<X_TERMS>(u * 2.0 - 1.0);
            let y_basis = chebyshev_basis::<Y_TERMS>(v * 2.0 - 1.0);
            let mut value = 0.0;
            for y_term in 0..Y_TERMS {
                for x_term in 0..X_TERMS {
                    value +=
                        coefficients[y_term * X_TERMS + x_term] * x_basis[x_term] * y_basis[y_term];
                }
            }
            value
        }
        BackgroundModel::Reconstruction { image, floor } => sample_bilinear(
            image,
            u * image.width().saturating_sub(1) as f64,
            v * image.height().saturating_sub(1) as f64,
        )
        .max(*floor),
    }
    .clamp(32.0, 255.0)
}

/// Split calibration intentionally uses the frozen legacy surface solver so
/// layout decisions stay stable; final rendering uses the validated Cholesky
/// model above.
pub fn normalize_illumination_for_layout(source: &GrayImage) -> GrayImage {
    let preparation = prepare_illumination(source);
    normalize_illumination_for_layout_prepared(source, &preparation)
}

pub fn prepare_illumination(source: &GrayImage) -> IlluminationPreparation {
    let (small, candidate) = reconstructed_background_for_test(source);
    let surface_basis = SurfaceBasis::new(small.width(), small.height());
    IlluminationPreparation {
        small,
        candidate,
        surface_basis,
    }
}

pub fn normalize_illumination_for_layout_prepared(
    source: &GrayImage,
    preparation: &IlluminationPreparation,
) -> GrayImage {
    let model = fit_masked_surface_legacy_with_basis(
        &preparation.small,
        &preparation.candidate,
        &preparation.surface_basis,
    )
    .map(BackgroundModel::Surface)
    .unwrap_or_else(|| reconstruction_fallback(preparation.candidate.clone()));
    // Layout thresholds, crop geometry, and deskew calibration are frozen to
    // the historical 240 endpoint. The quality raster may map paper to 255,
    // but feeding that display decision back into geometry causes subpixel
    // preview/final shifts and makes exact glyph coordinates disagree across
    // source resolutions.
    normalize_with_model_target(source, &model, LAYOUT_WHITE_TARGET)
}

pub fn normalize_illumination_prepared_with_masks(
    source: &GrayImage,
    model_exclusion_mask: Option<&BinaryImage>,
    semantic_preservation_alpha: Option<&GrayImage>,
    photo_preservation_alpha: Option<&GrayImage>,
    paper_shoulder_protection_mask: Option<&BinaryImage>,
    preparation: IlluminationPreparation,
) -> GrayImage {
    let model_exclusion_mask = non_empty_binary(model_exclusion_mask);
    let semantic_preservation_alpha = non_empty_gray(semantic_preservation_alpha);
    let photo_preservation_alpha = non_empty_gray(photo_preservation_alpha);
    let paper_shoulder_protection_mask = non_empty_binary(paper_shoulder_protection_mask);
    let paper_model = paper_background_model(preparation, model_exclusion_mask);
    let mut normalized = normalize_with_model(source, &paper_model);
    let semantic_lut = semantic_preservation_alpha.map(|_| semantic_gain_lut(source));
    calibrate_paper_field(
        &mut normalized,
        None,
        model_exclusion_mask,
        paper_shoulder_protection_mask,
    );
    if let (Some(alpha), Some(lut)) = (semantic_preservation_alpha, semantic_lut.as_ref()) {
        blend_preserved_luminance(source, Some(lut), &mut normalized, alpha);
    }
    if let Some(alpha) = photo_preservation_alpha {
        blend_preserved_luminance(source, None, &mut normalized, alpha);
    }
    normalized
}

#[doc(hidden)]
pub fn reconstructed_background_for_test(source: &GrayImage) -> (GrayImage, GrayImage) {
    let small = source.downscale_to_fit(300, 300);
    let small = if small.stride() == small.width() {
        small
    } else {
        let mut packed = Vec::with_capacity(small.width().saturating_mul(small.height()));
        for y in 0..small.height() {
            packed.extend_from_slice(small.row(y));
        }
        GrayImage::from_vec(small.width(), small.height(), small.width(), packed)
            .expect("packed grayscale buffer matches dimensions")
    };
    let radius = ((small.width().min(small.height()) as f64 * 0.025).round() as usize).clamp(2, 12);
    let inverted = invert(&small);
    let marker = dilate_gray(&inverted, radius, radius);
    let reconstructed = reconstruct_gray(&marker, &inverted);
    let candidate = invert(&reconstructed);
    (small, candidate)
}

fn reconstruction_fallback(candidate: GrayImage) -> BackgroundModel {
    let floor = robust_image_percentile(&candidate, 0.5) * 0.5;
    BackgroundModel::Reconstruction {
        image: candidate,
        floor,
    }
}

/// A quality-render correction field must be smoother than any printable page
/// content. The reconstructed image is useful while selecting paper samples,
/// but using it as the divisor copies maps, halftones, and bleed-through into
/// the correction field and creates bright halos around their boundaries.
///
/// When the robust surface fit is unavailable, prefer one page-wide paper
/// anchor. It cannot remove a local shadow, but it also cannot invent content-
/// shaped illumination. Layout analysis keeps its frozen reconstruction
/// fallback because changing that field would move split/crop calibration.
fn constant_surface_fallback(candidate: &GrayImage) -> BackgroundModel {
    let mut coefficients = vec![0.0; SURFACE_TERMS];
    coefficients[0] = robust_image_percentile(candidate, 0.5).clamp(32.0, 255.0);
    BackgroundModel::Surface(coefficients)
}

fn normalize_with_model(source: &GrayImage, model: &BackgroundModel) -> GrayImage {
    normalize_with_model_target(source, model, PAPER_WHITE_TARGET)
}

fn normalize_with_model_target(
    source: &GrayImage,
    model: &BackgroundModel,
    white_target: f64,
) -> GrayImage {
    let width = source.width();
    let height = source.height();
    let mut normalized = GrayImage::new(width, height, 255);
    if width == 0 || height == 0 {
        return normalized;
    }
    match model {
        BackgroundModel::Surface(coefficients) => {
            let x_basis_soa = transpose_chebyshev(&precompute_chebyshev::<X_TERMS>(width));
            let y_basis = precompute_chebyshev::<Y_TERMS>(height);
            normalized
                .data_mut()
                .par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, output_row)| {
                    let mut row_coefficients = [0.0; X_TERMS];
                    for y_term in 0..Y_TERMS {
                        for x_term in 0..X_TERMS {
                            row_coefficients[x_term] +=
                                coefficients[y_term * X_TERMS + x_term] * y_basis[y][y_term];
                        }
                    }
                    let source_row = source.row(y);
                    normalize_surface_row(
                        output_row,
                        source_row,
                        &x_basis_soa,
                        &row_coefficients,
                        white_target,
                    );
                });
        }
        BackgroundModel::Reconstruction { image, floor } => {
            let floor = *floor;
            let bg_w = image.width();
            let bg_h = image.height();
            let max_x = bg_w.saturating_sub(1);
            let max_y = bg_h.saturating_sub(1);
            let x_interp: Vec<(usize, usize, f64, f64)> = (0..width)
                .map(|x| {
                    let sx = source_coordinate(x, width, bg_w);
                    let x0 = sx.floor().clamp(0.0, max_x as f64) as usize;
                    let x1 = (x0 + 1).min(max_x);
                    let fx = sx - x0 as f64;
                    (x0, x1, 1.0 - fx, fx)
                })
                .collect();
            let bg_floor = floor.max(32.0);
            normalized
                .data_mut()
                .par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, output_row)| {
                    let sy = source_coordinate(y, height, bg_h);
                    let y0 = sy.floor().clamp(0.0, max_y as f64) as usize;
                    let y1 = (y0 + 1).min(max_y);
                    let fy = sy - y0 as f64;
                    let omfy = 1.0 - fy;
                    let row0 = image.row(y0);
                    let row1 = image.row(y1);
                    let source_row = source.row(y);
                    normalize_reconstruction_row(
                        output_row,
                        source_row,
                        row0,
                        row1,
                        &x_interp,
                        omfy,
                        fy,
                        bg_floor,
                        white_target,
                    );
                });
        }
    }
    normalized
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn normalize_reconstruction_row(
    output_row: &mut [u8],
    source_row: &[u8],
    bg_row0: &[u8],
    bg_row1: &[u8],
    x_interp: &[(usize, usize, f64, f64)],
    omfy: f64,
    fy: f64,
    bg_floor: f64,
    white_target: f64,
) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f64x2, f64x2_add, f64x2_div, f64x2_extract_lane, f64x2_ge, f64x2_max, f64x2_min,
            f64x2_mul, f64x2_splat, f64x2_sub, f64x2_trunc, v128_and,
        };
        let len = output_row.len();
        let v_omfy = f64x2_splat(omfy);
        let v_fy = f64x2_splat(fy);
        let v_floor = f64x2_splat(bg_floor);
        let v_255 = f64x2_splat(255.0);
        let v_white = f64x2_splat(white_target);
        let v_half = f64x2_splat(0.5);
        let v_one = f64x2_splat(1.0);
        let mut x = 0usize;
        while x + 2 <= len {
            let (a0, a1, a_omfx, a_fx) = x_interp[x];
            let (b0, b1, b_omfx, b_fx) = x_interp[x + 1];
            let omfx = f64x2(a_omfx, b_omfx);
            let fx = f64x2(a_fx, b_fx);
            let tl = f64x2(f64::from(bg_row0[a0]), f64::from(bg_row0[b0]));
            let tr = f64x2(f64::from(bg_row0[a1]), f64::from(bg_row0[b1]));
            let bl = f64x2(f64::from(bg_row1[a0]), f64::from(bg_row1[b0]));
            let br = f64x2(f64::from(bg_row1[a1]), f64::from(bg_row1[b1]));
            let top = f64x2_add(f64x2_mul(tl, omfx), f64x2_mul(tr, fx));
            let bottom = f64x2_add(f64x2_mul(bl, omfx), f64x2_mul(br, fx));
            let interp = f64x2_add(f64x2_mul(top, v_omfy), f64x2_mul(bottom, v_fy));
            let bg = f64x2_min(f64x2_max(interp, v_floor), v_255);
            let samples = f64x2(f64::from(source_row[x]), f64::from(source_row[x + 1]));
            let scaled = f64x2_div(f64x2_mul(samples, v_white), bg);
            let trunc = f64x2_trunc(scaled);
            let carry = v128_and(f64x2_ge(f64x2_sub(scaled, trunc), v_half), v_one);
            let rounded = f64x2_min(f64x2_add(trunc, carry), v_255);
            output_row[x] = f64x2_extract_lane::<0>(rounded) as u8;
            output_row[x + 1] = f64x2_extract_lane::<1>(rounded) as u8;
            x += 2;
        }
        if x < len {
            let (x0, x1, omfx, fx) = x_interp[x];
            let top = f64::from(bg_row0[x0]) * omfx + f64::from(bg_row0[x1]) * fx;
            let bottom = f64::from(bg_row1[x0]) * omfx + f64::from(bg_row1[x1]) * fx;
            let bg = (top * omfy + bottom * fy).max(bg_floor).min(255.0);
            let scaled = f64::from(source_row[x]) * white_target / bg;
            let trunc = scaled.trunc();
            let rounded = if scaled - trunc >= 0.5 {
                trunc + 1.0
            } else {
                trunc
            };
            output_row[x] = rounded.min(255.0) as u8;
        }
    }

    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddq_f64, vcvtq_u64_f64, vdivq_f64, vdupq_n_f64, vgetq_lane_u64, vld1q_f64,
            vmaxnmq_f64, vminnmq_f64, vmulq_f64, vrndaq_f64,
        };
        let len = output_row.len();
        let mut x = 0usize;
        // SAFETY: `x + 2 <= len == output_row.len() == source_row.len() == x_interp.len()`.
        // Uses separate `vmulq_f64` and `vaddq_f64` (never FMA) for exact IEEE-754 parity.
        unsafe {
            let v_omfy = vdupq_n_f64(omfy);
            let v_fy = vdupq_n_f64(fy);
            let v_floor = vdupq_n_f64(bg_floor);
            let v_zero = vdupq_n_f64(0.0);
            let v_255 = vdupq_n_f64(255.0);
            let v_white = vdupq_n_f64(white_target);
            while x + 2 <= len {
                let (a0, a1, a_omfx, a_fx) = x_interp[x];
                let (b0, b1, b_omfx, b_fx) = x_interp[x + 1];
                let omfx = vld1q_f64([a_omfx, b_omfx].as_ptr());
                let fx = vld1q_f64([a_fx, b_fx].as_ptr());
                let tl = vld1q_f64([f64::from(bg_row0[a0]), f64::from(bg_row0[b0])].as_ptr());
                let tr = vld1q_f64([f64::from(bg_row0[a1]), f64::from(bg_row0[b1])].as_ptr());
                let bl = vld1q_f64([f64::from(bg_row1[a0]), f64::from(bg_row1[b0])].as_ptr());
                let br = vld1q_f64([f64::from(bg_row1[a1]), f64::from(bg_row1[b1])].as_ptr());
                let top = vaddq_f64(vmulq_f64(tl, omfx), vmulq_f64(tr, fx));
                let bottom = vaddq_f64(vmulq_f64(bl, omfx), vmulq_f64(br, fx));
                let interp = vaddq_f64(vmulq_f64(top, v_omfy), vmulq_f64(bottom, v_fy));
                let bg = vminnmq_f64(vmaxnmq_f64(interp, v_floor), v_255);
                let samples =
                    vld1q_f64([f64::from(source_row[x]), f64::from(source_row[x + 1])].as_ptr());
                let scaled = vdivq_f64(vmulq_f64(samples, v_white), bg);
                let rounded = vminnmq_f64(vmaxnmq_f64(vrndaq_f64(scaled), v_zero), v_255);
                let ints = vcvtq_u64_f64(rounded);
                output_row[x] = vgetq_lane_u64(ints, 0) as u8;
                output_row[x + 1] = vgetq_lane_u64(ints, 1) as u8;
                x = x.wrapping_add(2);
            }
        }
        if x < len {
            let (x0, x1, omfx, fx) = x_interp[x];
            let top = f64::from(bg_row0[x0]) * omfx + f64::from(bg_row0[x1]) * fx;
            let bottom = f64::from(bg_row1[x0]) * omfx + f64::from(bg_row1[x1]) * fx;
            let bg = (top * omfy + bottom * fy).clamp(bg_floor, 255.0);
            output_row[x] = (f64::from(source_row[x]) * white_target / bg)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        let mut x = 0usize;
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                x = normalize_reconstruction_row_avx2(
                    output_row,
                    source_row,
                    bg_row0,
                    bg_row1,
                    x_interp,
                    omfy,
                    fy,
                    bg_floor,
                    white_target,
                );
            }
        }
        for ((target, &sample), &(x0, x1, omfx, fx)) in output_row[x..]
            .iter_mut()
            .zip(&source_row[x..])
            .zip(&x_interp[x..])
        {
            let top = f64::from(bg_row0[x0]) * omfx + f64::from(bg_row0[x1]) * fx;
            let bottom = f64::from(bg_row1[x0]) * omfx + f64::from(bg_row1[x1]) * fx;
            let bg = (top * omfy + bottom * fy).clamp(bg_floor, 255.0);
            *target = (f64::from(sample) * white_target / bg)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    for ((target, &sample), &(x0, x1, omfx, fx)) in
        output_row.iter_mut().zip(source_row).zip(x_interp)
    {
        let top = f64::from(bg_row0[x0]) * omfx + f64::from(bg_row0[x1]) * fx;
        let bottom = f64::from(bg_row1[x0]) * omfx + f64::from(bg_row1[x1]) * fx;
        let bg = (top * omfy + bottom * fy).clamp(bg_floor, 255.0);
        *target = (f64::from(sample) * white_target / bg)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn normalize_reconstruction_row_avx2(
    output_row: &mut [u8],
    source_row: &[u8],
    bg_row0: &[u8],
    bg_row1: &[u8],
    x_interp: &[(usize, usize, f64, f64)],
    omfy: f64,
    fy: f64,
    bg_floor: f64,
    white_target: f64,
) -> usize {
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_and_pd, _mm256_cmp_pd, _mm256_cvtepi32_pd, _mm256_cvttpd_epi32,
        _mm256_div_pd, _mm256_max_pd, _mm256_min_pd, _mm256_mul_pd, _mm256_round_pd,
        _mm256_set1_pd, _mm256_set_pd, _mm256_sub_pd, _mm_cvtepu8_epi32, _mm_cvtsi128_si32,
        _mm_cvtsi32_si128, _mm_packus_epi16, _mm_packus_epi32, _CMP_GE_OQ, _MM_FROUND_NO_EXC,
        _MM_FROUND_TO_ZERO,
    };
    let len = output_row.len();
    let sp = source_row.as_ptr();
    let op = output_row.as_mut_ptr();
    let v_omfy = _mm256_set1_pd(omfy);
    let v_fy = _mm256_set1_pd(fy);
    let v_floor = _mm256_set1_pd(bg_floor);
    let v_zero = _mm256_set1_pd(0.0);
    let v_255 = _mm256_set1_pd(255.0);
    let v_white = _mm256_set1_pd(white_target);
    let v_half = _mm256_set1_pd(0.5);
    let v_one = _mm256_set1_pd(1.0);
    let mut x = 0usize;
    while x + 4 <= len {
        let (a0, a1, a_omfx, a_fx) = x_interp[x];
        let (b0, b1, b_omfx, b_fx) = x_interp[x + 1];
        let (c0, c1, c_omfx, c_fx) = x_interp[x + 2];
        let (d0, d1, d_omfx, d_fx) = x_interp[x + 3];
        let omfx = _mm256_set_pd(d_omfx, c_omfx, b_omfx, a_omfx);
        let fx = _mm256_set_pd(d_fx, c_fx, b_fx, a_fx);
        let tl = _mm256_set_pd(
            f64::from(bg_row0[d0]),
            f64::from(bg_row0[c0]),
            f64::from(bg_row0[b0]),
            f64::from(bg_row0[a0]),
        );
        let tr = _mm256_set_pd(
            f64::from(bg_row0[d1]),
            f64::from(bg_row0[c1]),
            f64::from(bg_row0[b1]),
            f64::from(bg_row0[a1]),
        );
        let bl = _mm256_set_pd(
            f64::from(bg_row1[d0]),
            f64::from(bg_row1[c0]),
            f64::from(bg_row1[b0]),
            f64::from(bg_row1[a0]),
        );
        let br = _mm256_set_pd(
            f64::from(bg_row1[d1]),
            f64::from(bg_row1[c1]),
            f64::from(bg_row1[b1]),
            f64::from(bg_row1[a1]),
        );
        let top = _mm256_add_pd(_mm256_mul_pd(tl, omfx), _mm256_mul_pd(tr, fx));
        let bottom = _mm256_add_pd(_mm256_mul_pd(bl, omfx), _mm256_mul_pd(br, fx));
        let interp = _mm256_add_pd(_mm256_mul_pd(top, v_omfy), _mm256_mul_pd(bottom, v_fy));
        let bg = _mm256_min_pd(_mm256_max_pd(interp, v_floor), v_255);
        let s4 = _mm_cvtsi32_si128(core::ptr::read_unaligned(sp.add(x).cast::<i32>()));
        let samples = _mm256_cvtepi32_pd(_mm_cvtepu8_epi32(s4));
        let scaled = _mm256_max_pd(_mm256_div_pd(_mm256_mul_pd(samples, v_white), bg), v_zero);
        let trunc = _mm256_round_pd(scaled, _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC);
        let carry = _mm256_and_pd(
            _mm256_cmp_pd(_mm256_sub_pd(scaled, trunc), v_half, _CMP_GE_OQ),
            v_one,
        );
        let rounded = _mm256_min_pd(_mm256_add_pd(trunc, carry), v_255);
        let ints = _mm256_cvttpd_epi32(rounded);
        let p16 = _mm_packus_epi32(ints, ints);
        let p8 = _mm_packus_epi16(p16, p16);
        core::ptr::write_unaligned(op.add(x).cast::<i32>(), _mm_cvtsi128_si32(p8));
        x = x.wrapping_add(4);
    }
    x
}

#[inline]
fn normalize_surface_row(
    output_row: &mut [u8],
    source_row: &[u8],
    x_basis: &[Vec<f64>; X_TERMS],
    row_coefficients: &[f64; X_TERMS],
    white_target: f64,
) {
    debug_assert_eq!(output_row.len(), source_row.len());
    debug_assert_eq!(output_row.len(), x_basis[0].len());

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f64x2, f64x2_add, f64x2_div, f64x2_extract_lane, f64x2_ge, f64x2_max, f64x2_min,
            f64x2_mul, f64x2_splat, f64x2_sub, f64x2_trunc, v128, v128_and, v128_load,
        };
        let len = output_row.len();
        let coeffs = std::array::from_fn::<_, X_TERMS, _>(|i| f64x2_splat(row_coefficients[i]));
        let ptrs: [*const f64; X_TERMS] = std::array::from_fn(|i| x_basis[i].as_ptr());
        let v32 = f64x2_splat(32.0);
        let v255 = f64x2_splat(255.0);
        let v_white = f64x2_splat(white_target);
        let v_half = f64x2_splat(0.5);
        let v_one = f64x2_splat(1.0);
        let mut x = 0usize;
        while x + 2 <= len {
            let mut sum = f64x2_splat(0.0);
            // SAFETY: `x + 2 <= len == x_basis[term].len()`, so loading two
            // contiguous `f64`s (16 bytes) at `ptrs[term].add(x)` is in bounds.
            unsafe {
                for term in 0..X_TERMS {
                    let basis_pair = v128_load(ptrs[term].add(x).cast::<v128>());
                    sum = f64x2_add(sum, f64x2_mul(coeffs[term], basis_pair));
                }
            }
            let bg = f64x2_min(f64x2_max(sum, v32), v255);
            let samples = f64x2(f64::from(source_row[x]), f64::from(source_row[x + 1]));
            let scaled = f64x2_div(f64x2_mul(samples, v_white), bg);
            let trunc = f64x2_trunc(scaled);
            let carry = v128_and(f64x2_ge(f64x2_sub(scaled, trunc), v_half), v_one);
            let rounded = f64x2_min(f64x2_add(trunc, carry), v255);
            output_row[x] = f64x2_extract_lane::<0>(rounded) as u8;
            output_row[x + 1] = f64x2_extract_lane::<1>(rounded) as u8;
            x += 2;
        }
        if x < len {
            let mut sum = 0.0;
            for term in 0..X_TERMS {
                sum += row_coefficients[term] * x_basis[term][x];
            }
            let background = sum.clamp(32.0, 255.0);
            output_row[x] = (f64::from(source_row[x]) * white_target / background)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddq_f64, vcvtq_u64_f64, vdivq_f64, vdupq_n_f64, vgetq_lane_u64, vld1q_f64,
            vmaxnmq_f64, vminnmq_f64, vmulq_f64, vrndaq_f64,
        };
        let len = output_row.len();
        let ptrs: [*const f64; X_TERMS] = std::array::from_fn(|i| x_basis[i].as_ptr());
        let mut x = 0usize;
        // SAFETY: `x + 4 <= len` / `x + 2 <= len == x_basis[term].len()`.
        // Uses separate `vmulq_f64` and `vaddq_f64` (no FMA) for exact IEEE-754 parity.
        unsafe {
            let coeffs = std::array::from_fn::<_, X_TERMS, _>(|i| vdupq_n_f64(row_coefficients[i]));
            let v32 = vdupq_n_f64(32.0);
            let v0 = vdupq_n_f64(0.0);
            let v255 = vdupq_n_f64(255.0);
            let v_white = vdupq_n_f64(white_target);
            while x + 4 <= len {
                let mut sum0 = v0;
                let mut sum1 = v0;
                for term in 0..X_TERMS {
                    let c = coeffs[term];
                    let p = ptrs[term].add(x);
                    sum0 = vaddq_f64(sum0, vmulq_f64(c, vld1q_f64(p)));
                    sum1 = vaddq_f64(sum1, vmulq_f64(c, vld1q_f64(p.add(2))));
                }
                let bg0 = vminnmq_f64(vmaxnmq_f64(sum0, v32), v255);
                let bg1 = vminnmq_f64(vmaxnmq_f64(sum1, v32), v255);
                let s0 =
                    vld1q_f64([f64::from(source_row[x]), f64::from(source_row[x + 1])].as_ptr());
                let s1 = vld1q_f64(
                    [f64::from(source_row[x + 2]), f64::from(source_row[x + 3])].as_ptr(),
                );
                let r0 = vminnmq_f64(
                    vmaxnmq_f64(vrndaq_f64(vdivq_f64(vmulq_f64(s0, v_white), bg0)), v0),
                    v255,
                );
                let r1 = vminnmq_f64(
                    vmaxnmq_f64(vrndaq_f64(vdivq_f64(vmulq_f64(s1, v_white), bg1)), v0),
                    v255,
                );
                let i0 = vcvtq_u64_f64(r0);
                let i1 = vcvtq_u64_f64(r1);
                output_row[x] = vgetq_lane_u64(i0, 0) as u8;
                output_row[x + 1] = vgetq_lane_u64(i0, 1) as u8;
                output_row[x + 2] = vgetq_lane_u64(i1, 0) as u8;
                output_row[x + 3] = vgetq_lane_u64(i1, 1) as u8;
                x = x.wrapping_add(4);
            }
            while x + 2 <= len {
                let mut sum = v0;
                for term in 0..X_TERMS {
                    sum = vaddq_f64(sum, vmulq_f64(coeffs[term], vld1q_f64(ptrs[term].add(x))));
                }
                let bg = vminnmq_f64(vmaxnmq_f64(sum, v32), v255);
                let s =
                    vld1q_f64([f64::from(source_row[x]), f64::from(source_row[x + 1])].as_ptr());
                let r = vminnmq_f64(
                    vmaxnmq_f64(vrndaq_f64(vdivq_f64(vmulq_f64(s, v_white), bg)), v0),
                    v255,
                );
                let ints = vcvtq_u64_f64(r);
                output_row[x] = vgetq_lane_u64(ints, 0) as u8;
                output_row[x + 1] = vgetq_lane_u64(ints, 1) as u8;
                x = x.wrapping_add(2);
            }
        }
        if x < len {
            let mut sum = 0.0;
            for term in 0..X_TERMS {
                sum += row_coefficients[term] * x_basis[term][x];
            }
            let background = sum.clamp(32.0, 255.0);
            output_row[x] = (f64::from(source_row[x]) * white_target / background)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        let mut x = 0usize;
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                x = normalize_surface_row_avx2(
                    output_row,
                    source_row,
                    x_basis,
                    row_coefficients,
                    white_target,
                );
            }
        }
        for k in x..output_row.len() {
            let mut sum = 0.0;
            for term in 0..X_TERMS {
                sum += row_coefficients[term] * x_basis[term][k];
            }
            let background = sum.clamp(32.0, 255.0);
            output_row[k] = (f64::from(source_row[k]) * white_target / background)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    for (x, (target, &sample)) in output_row.iter_mut().zip(source_row).enumerate() {
        let mut sum = 0.0;
        for term in 0..X_TERMS {
            sum += row_coefficients[term] * x_basis[term][x];
        }
        let background = sum.clamp(32.0, 255.0);
        *target = (f64::from(sample) * white_target / background)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn normalize_surface_row_avx2(
    output_row: &mut [u8],
    source_row: &[u8],
    x_basis: &[Vec<f64>; X_TERMS],
    row_coefficients: &[f64; X_TERMS],
    white_target: f64,
) -> usize {
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_and_pd, _mm256_cmp_pd, _mm256_cvtepi32_pd, _mm256_cvttpd_epi32,
        _mm256_div_pd, _mm256_loadu_pd, _mm256_max_pd, _mm256_min_pd, _mm256_mul_pd,
        _mm256_round_pd, _mm256_set1_pd, _mm256_sub_pd, _mm_cvtepu8_epi32, _mm_cvtsi128_si32,
        _mm_cvtsi32_si128, _mm_packus_epi16, _mm_packus_epi32, _CMP_GE_OQ, _MM_FROUND_NO_EXC,
        _MM_FROUND_TO_ZERO,
    };
    let len = output_row.len();
    let coeffs = std::array::from_fn::<_, X_TERMS, _>(|i| _mm256_set1_pd(row_coefficients[i]));
    let ptrs: [*const f64; X_TERMS] = std::array::from_fn(|i| x_basis[i].as_ptr());
    let sp = source_row.as_ptr();
    let op = output_row.as_mut_ptr();
    let v32 = _mm256_set1_pd(32.0);
    let v0 = _mm256_set1_pd(0.0);
    let v255 = _mm256_set1_pd(255.0);
    let v_white = _mm256_set1_pd(white_target);
    let v_half = _mm256_set1_pd(0.5);
    let v_one = _mm256_set1_pd(1.0);
    let mut x = 0usize;
    while x + 4 <= len {
        let mut sum = v0;
        for term in 0..X_TERMS {
            sum = _mm256_add_pd(
                sum,
                _mm256_mul_pd(coeffs[term], _mm256_loadu_pd(ptrs[term].add(x))),
            );
        }
        let bg = _mm256_min_pd(_mm256_max_pd(sum, v32), v255);
        let s4 = _mm_cvtsi32_si128(core::ptr::read_unaligned(sp.add(x).cast::<i32>()));
        let samples = _mm256_cvtepi32_pd(_mm_cvtepu8_epi32(s4));
        let scaled = _mm256_max_pd(_mm256_div_pd(_mm256_mul_pd(samples, v_white), bg), v0);
        let trunc = _mm256_round_pd(scaled, _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC);
        let carry = _mm256_and_pd(
            _mm256_cmp_pd(_mm256_sub_pd(scaled, trunc), v_half, _CMP_GE_OQ),
            v_one,
        );
        let rounded = _mm256_min_pd(_mm256_add_pd(trunc, carry), v255);
        let ints = _mm256_cvttpd_epi32(rounded);
        let p16 = _mm_packus_epi32(ints, ints);
        let p8 = _mm_packus_epi16(p16, p16);
        core::ptr::write_unaligned(op.add(x).cast::<i32>(), _mm_cvtsi128_si32(p8));
        x = x.wrapping_add(4);
    }
    x
}

fn normalize_rgb_with_model(source: &RgbImage, model: &BackgroundModel) -> RgbImage {
    let width = source.width();
    let height = source.height();
    let mut normalized = RgbImage::new(width, height, [255; 3]);
    if width == 0 || height == 0 {
        return normalized;
    }
    match model {
        BackgroundModel::Surface(coefficients) => {
            let x_basis = precompute_chebyshev::<X_TERMS>(width);
            let y_basis = precompute_chebyshev::<Y_TERMS>(height);
            normalized
                .data_mut()
                .par_chunks_mut(width * 3)
                .enumerate()
                .for_each(|(y, output_row)| {
                    let mut row_coefficients = [0.0; X_TERMS];
                    for y_term in 0..Y_TERMS {
                        for x_term in 0..X_TERMS {
                            row_coefficients[x_term] +=
                                coefficients[y_term * X_TERMS + x_term] * y_basis[y][y_term];
                        }
                    }
                    let source_row = source.row(y);
                    for (x, (target, source_pixel)) in output_row
                        .chunks_exact_mut(3)
                        .zip(source_row.chunks_exact(3))
                        .enumerate()
                    {
                        let background = row_coefficients
                            .iter()
                            .zip(&x_basis[x])
                            .map(|(coefficient, basis)| coefficient * basis)
                            .sum::<f64>()
                            .clamp(32.0, 255.0);
                        let factor = PAPER_WHITE_TARGET / background;
                        target.copy_from_slice(&scale_rgb_pixel(
                            [source_pixel[0], source_pixel[1], source_pixel[2]],
                            factor,
                        ));
                    }
                });
        }
        BackgroundModel::Reconstruction { image, floor } => {
            let bg_floor = floor.max(32.0);
            let bg_w = image.width();
            let bg_h = image.height();
            let max_x = bg_w.saturating_sub(1);
            let max_y = bg_h.saturating_sub(1);
            let x_interp: Vec<(usize, usize, f64, f64)> = (0..width)
                .map(|x| {
                    let sx = source_coordinate(x, width, bg_w);
                    let x0 = sx.floor().clamp(0.0, max_x as f64) as usize;
                    let x1 = (x0 + 1).min(max_x);
                    let fx = sx - x0 as f64;
                    (x0, x1, 1.0 - fx, fx)
                })
                .collect();
            normalized
                .data_mut()
                .par_chunks_mut(width * 3)
                .enumerate()
                .for_each(|(y, output_row)| {
                    let sy = source_coordinate(y, height, bg_h);
                    let y0 = sy.floor().clamp(0.0, max_y as f64) as usize;
                    let y1 = (y0 + 1).min(max_y);
                    let fy = sy - y0 as f64;
                    let omfy = 1.0 - fy;
                    let bg_row0 = image.row(y0);
                    let bg_row1 = image.row(y1);
                    let source_row = source.row(y);
                    for ((target, source_pixel), &(x0, x1, omfx, fx)) in output_row
                        .chunks_exact_mut(3)
                        .zip(source_row.chunks_exact(3))
                        .zip(&x_interp)
                    {
                        let top = f64::from(bg_row0[x0]) * omfx + f64::from(bg_row0[x1]) * fx;
                        let bottom = f64::from(bg_row1[x0]) * omfx + f64::from(bg_row1[x1]) * fx;
                        let background = (top * omfy + bottom * fy).clamp(bg_floor, 255.0);
                        let factor = PAPER_WHITE_TARGET / background;
                        target.copy_from_slice(&scale_rgb_pixel(
                            [source_pixel[0], source_pixel[1], source_pixel[2]],
                            factor,
                        ));
                    }
                });
        }
    }
    normalized
}

/// Corrects semantic gray/color content with one robust page-white anchor.
///
/// A high-order spatial surface fitted from the thin paper remainder around a
/// large map is underconstrained and can flatten the map into white. The 95th
/// percentile is a shade-independent estimate of the page's light stock: the
/// multiplicative transform keeps relative semantic contrast while mapping
/// the page's light field toward display white.
fn semantic_paper_anchor(source: &GrayImage) -> f64 {
    let visible_pixels = (source.width() as u64).saturating_mul(source.height() as u64);
    if visible_pixels == 0 {
        return 255.0;
    }
    let histogram = source.histogram();
    let target = visible_pixels.saturating_sub(1).saturating_mul(95) / 100;
    let mut cumulative = 0u64;
    histogram
        .iter()
        .position(|&count| {
            cumulative += count;
            cumulative > target
        })
        .unwrap_or(255)
        .max(32) as f64
}

fn gain_lut(gain: f64) -> [u8; 256] {
    std::array::from_fn(|value| (value as f64 * gain).round().clamp(0.0, 255.0) as u8)
}

fn semantic_gain_lut(luminance: &GrayImage) -> [u8; 256] {
    gain_lut(PAPER_WHITE_TARGET / semantic_paper_anchor(luminance))
}

const PAPER_CALIBRATION_MAX_SAMPLES: usize = 200_000;

fn paper_calibration_sample_stride(width: usize, height: usize) -> usize {
    ((width.saturating_mul(height) / PAPER_CALIBRATION_MAX_SAMPLES).max(1) as f64)
        .sqrt()
        .ceil() as usize
}

#[inline]
fn paper_calibration_mask_at(
    mask: Option<&BinaryImage>,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> bool {
    mask.is_some_and(|mask| {
        let mask_x = x.saturating_mul(mask.width()) / width.max(1);
        let mask_y = y.saturating_mul(mask.height()) / height.max(1);
        mask.get(
            mask_x.min(mask.width().saturating_sub(1)),
            mask_y.min(mask.height().saturating_sub(1)),
        )
    })
}

struct PaperFieldLuminanceCalibration {
    paper_luminance: u8,
    apply_paper_shoulder: bool,
}

fn sample_normalized_luminance_grid(
    source: &GrayImage,
    model: &BackgroundModel,
    sample_stride: usize,
) -> Vec<u8> {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let sampled_width = width.div_ceil(sample_stride);
    let sampled_height = height.div_ceil(sample_stride);
    let mut sampled = vec![0u8; sampled_width * sampled_height];
    match model {
        BackgroundModel::Surface(coefficients) => {
            let x_basis: Vec<[f64; X_TERMS]> = (0..width)
                .step_by(sample_stride)
                .map(|x| chebyshev_basis::<X_TERMS>(normalized_coordinate(x, width)))
                .collect();
            sampled
                .par_chunks_mut(sampled_width)
                .enumerate()
                .for_each(|(sy, output_row)| {
                    let y = sy * sample_stride;
                    let y_values = chebyshev_basis::<Y_TERMS>(normalized_coordinate(y, height));
                    let mut row_coefficients = [0.0; X_TERMS];
                    for y_term in 0..Y_TERMS {
                        for x_term in 0..X_TERMS {
                            row_coefficients[x_term] +=
                                coefficients[y_term * X_TERMS + x_term] * y_values[y_term];
                        }
                    }
                    let source_row = source.row(y);
                    for (sx, target) in output_row.iter_mut().enumerate() {
                        let x = sx * sample_stride;
                        let b = &x_basis[sx];
                        let mut sum = 0.0;
                        for term in 0..X_TERMS {
                            sum += row_coefficients[term] * b[term];
                        }
                        let background = sum.clamp(32.0, 255.0);
                        *target = (f64::from(source_row[x]) * PAPER_WHITE_TARGET / background)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                });
        }
        BackgroundModel::Reconstruction { image, floor } => {
            let floor = *floor;
            sampled
                .par_chunks_mut(sampled_width)
                .enumerate()
                .for_each(|(sy, output_row)| {
                    let y = sy * sample_stride;
                    let source_y = source_coordinate(y, height, image.height());
                    let source_row = source.row(y);
                    for (sx, target) in output_row.iter_mut().enumerate() {
                        let x = sx * sample_stride;
                        let background = sample_bilinear(
                            image,
                            source_coordinate(x, width, image.width()),
                            source_y,
                        )
                        .max(floor)
                        .clamp(32.0, 255.0);
                        *target = (f64::from(source_row[x]) * PAPER_WHITE_TARGET / background)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                });
        }
    }
    sampled
}

fn calibrate_rgb_paper_field_from_model(
    luminance: &GrayImage,
    paper_model: &BackgroundModel,
    normalized_color: &mut RgbImage,
    sampling_exclusion_mask: Option<&BinaryImage>,
) {
    let width = luminance.width();
    let height = luminance.height();
    if width == 0 || height == 0 {
        return;
    }
    let sample_stride = paper_calibration_sample_stride(width, height);
    let sampled_width = width.div_ceil(sample_stride);
    let sampled = sample_normalized_luminance_grid(luminance, paper_model, sample_stride);
    let _ = calibrate_paper_field_core(
        width,
        height,
        sample_stride,
        |sx, sy, _x, _y| sampled[sy * sampled_width + sx],
        Some(normalized_color),
        sampling_exclusion_mask,
        None,
    );
}

/// The spatial background solve can flatten illumination while leaving a
/// uniform colored paper cast because it applies one luminance gain to all RGB
/// channels. A second calibration is therefore a required post-condition for
/// color as well as Mixed output: find the dominant, spatially distributed
/// paper cluster, map it to display white, and use the same samples for RGB
/// white balance. When a picture mask exists, protected picture pixels are
/// untouched. Without one, the global per-channel gain is a conventional white
/// balance: it removes the paper cast while retaining independent chroma.
fn calibrate_paper_field(
    normalized_luminance: &mut GrayImage,
    normalized_color: Option<&mut RgbImage>,
    sampling_exclusion_mask: Option<&BinaryImage>,
    paper_shoulder_protection_mask: Option<&BinaryImage>,
) {
    let width = normalized_luminance.width();
    let height = normalized_luminance.height();
    let paper_shoulder_protection_mask = non_empty_binary(paper_shoulder_protection_mask);
    let sample_stride = paper_calibration_sample_stride(width, height);
    let Some(calibration) = calibrate_paper_field_core(
        width,
        height,
        sample_stride,
        |_sx, _sy, x, y| normalized_luminance.get(x, y),
        normalized_color,
        sampling_exclusion_mask,
        paper_shoulder_protection_mask,
    ) else {
        return;
    };

    // Scanner show-through and broad lighting bands form a shallow shoulder
    // immediately below the dominant paper mode. A linear white-point gain
    // leaves that shoulder visibly gray. Lift it with a smooth, page-relative
    // knee while keeping deeper ink on the ordinary multiplicative curve.
    // True tone is restored by its ownership field after this paper endpoint
    // is produced; text stays on the monotonic curve and is darkened later.
    let paper = f64::from(calibration.paper_luminance).max(1.0);
    let knee_low = (paper - 64.0).max(0.0);
    let apply_paper_shoulder = calibration.apply_paper_shoulder;
    let scaled_lut: [u8; 256] =
        std::array::from_fn(|value| (value as f64 * 255.0 / paper).round().clamp(0.0, 255.0) as u8);
    let shoulder_lut: [u8; 256] = std::array::from_fn(|pixel| {
        let value = pixel as f64;
        let scaled = value * 255.0 / paper;
        let normalized = if !apply_paper_shoulder || value <= knee_low {
            scaled
        } else {
            let t = ((value - knee_low) / (paper - knee_low).max(1.0)).clamp(0.0, 1.0);
            // Ease out quickly so a broad, low-contrast paper shoulder
            // reaches white without a hard contour.
            let weight = 1.0 - (1.0 - t).powi(3);
            scaled * (1.0 - weight) + 255.0 * weight
        };
        normalized.round().clamp(0.0, 255.0) as u8
    });
    if !apply_paper_shoulder || paper_shoulder_protection_mask.is_none() {
        let lut = if apply_paper_shoulder {
            &shoulder_lut
        } else {
            &scaled_lut
        };
        normalized_luminance
            .data_mut()
            .par_chunks_mut(width)
            .for_each(|row| {
                for pixel in row.iter_mut() {
                    *pixel = lut[usize::from(*pixel)];
                }
            });
    } else if let Some(mask) =
        paper_shoulder_protection_mask.filter(|m| m.width() == width && m.height() == height)
    {
        normalized_luminance
            .data_mut()
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                let mask_words = mask.row_words(y);
                let full_words = width / 32;
                for (wi, &word) in mask_words.iter().enumerate().take(full_words) {
                    let base = wi * 32;
                    let slice = &mut row[base..base + 32];
                    if word == 0 {
                        for pixel in slice.iter_mut() {
                            *pixel = shoulder_lut[usize::from(*pixel)];
                        }
                    } else if word == u32::MAX {
                        for pixel in slice.iter_mut() {
                            *pixel = scaled_lut[usize::from(*pixel)];
                        }
                    } else {
                        for (bit, pixel) in slice.iter_mut().enumerate() {
                            let idx = usize::from(*pixel);
                            *pixel = if (word & (1u32 << (31 - bit))) != 0 {
                                scaled_lut[idx]
                            } else {
                                shoulder_lut[idx]
                            };
                        }
                    }
                }
                let rem_base = full_words * 32;
                if rem_base < width {
                    let word = mask_words[full_words];
                    for (bit, pixel) in row[rem_base..width].iter_mut().enumerate() {
                        let idx = usize::from(*pixel);
                        *pixel = if (word & (1u32 << (31 - bit))) != 0 {
                            scaled_lut[idx]
                        } else {
                            shoulder_lut[idx]
                        };
                    }
                }
            });
    } else {
        normalized_luminance
            .data_mut()
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let index = usize::from(*pixel);
                    *pixel = if paper_calibration_mask_at(
                        paper_shoulder_protection_mask,
                        x,
                        y,
                        width,
                        height,
                    ) {
                        scaled_lut[index]
                    } else {
                        shoulder_lut[index]
                    };
                }
            });
    }
}

fn calibrate_paper_field_core(
    width: usize,
    height: usize,
    sample_stride: usize,
    sample_luminance: impl Fn(usize, usize, usize, usize) -> u8,
    normalized_color: Option<&mut RgbImage>,
    sampling_exclusion_mask: Option<&BinaryImage>,
    paper_shoulder_protection_mask: Option<&BinaryImage>,
) -> Option<PaperFieldLuminanceCalibration> {
    const CLUSTER_RADIUS: usize = 10;
    const MIN_CLUSTER_COVERAGE_DENOMINATOR: usize = 5;
    const MIN_SPATIAL_EXTENT_DENOMINATOR: usize = 3;

    let paper_shoulder_protection_mask = non_empty_binary(paper_shoulder_protection_mask);
    let sampling_exclusion_mask = non_empty_binary(sampling_exclusion_mask).filter(|mask| {
        // A near-page-sized map/picture mask has no useful "outside" paper
        // sample. Its renderer ownership field will restore true tone later;
        // paper calibration must still find the dominant light field inside
        // the geometry so the map's unprinted stock can become white.
        mask.count_black() as f64 / (mask.width().saturating_mul(mask.height()).max(1) as f64)
            < 0.60
    });
    debug_assert!(normalized_color
        .as_ref()
        .is_none_or(|color| color.width() == width && color.height() == height));
    let mut histogram = [0usize; 256];
    let mut sampled_outside = 0usize;
    for (sy, y) in (0..height).step_by(sample_stride).enumerate() {
        for (sx, x) in (0..width).step_by(sample_stride).enumerate() {
            if paper_calibration_mask_at(sampling_exclusion_mask, x, y, width, height)
                || paper_calibration_mask_at(paper_shoulder_protection_mask, x, y, width, height)
            {
                continue;
            }
            sampled_outside += 1;
            histogram[usize::from(sample_luminance(sx, sy, x, y))] += 1;
        }
    }
    let minimum_samples = 128usize.min(sampled_outside).max(sampled_outside / 100);
    if sampled_outside < minimum_samples || sampled_outside == 0 {
        return None;
    }

    let quantile = |numerator: usize, denominator: usize| {
        let target = sampled_outside.saturating_sub(1) * numerator / denominator;
        let mut cumulative = 0usize;
        histogram
            .iter()
            .position(|count| {
                cumulative += count;
                cumulative > target
            })
            .unwrap_or(255)
    };
    let median = quantile(1, 2);
    let first_center = median.saturating_sub(CLUSTER_RADIUS);
    let mut cluster_center = first_center;
    let mut cluster_count = 0usize;
    for center in first_center..=255 {
        let first = center.saturating_sub(CLUSTER_RADIUS);
        let last = (center + CLUSTER_RADIUS).min(255);
        let count = histogram[first..=last].iter().sum::<usize>();
        if count > cluster_count {
            cluster_center = center;
            cluster_count = count;
        }
    }
    if cluster_count < minimum_samples.max(sampled_outside / MIN_CLUSTER_COVERAGE_DENOMINATOR) {
        return None;
    }

    let cluster_first = cluster_center.saturating_sub(CLUSTER_RADIUS);
    let cluster_last = (cluster_center + CLUSTER_RADIUS).min(255);
    let mut luminance_histogram = [0usize; 256];
    let mut luminance_sample_count = 0usize;
    let mut channel_histograms = [[0usize; 256]; 3];
    let mut minimum_x = width;
    let mut maximum_x = 0usize;
    let mut minimum_y = height;
    let mut maximum_y = 0usize;
    for (sy, y) in (0..height).step_by(sample_stride).enumerate() {
        for (sx, x) in (0..width).step_by(sample_stride).enumerate() {
            if paper_calibration_mask_at(sampling_exclusion_mask, x, y, width, height)
                || paper_calibration_mask_at(paper_shoulder_protection_mask, x, y, width, height)
            {
                continue;
            }
            let luminance = sample_luminance(sx, sy, x, y);
            if usize::from(luminance) < cluster_first || usize::from(luminance) > cluster_last {
                continue;
            }
            luminance_histogram[usize::from(luminance)] += 1;
            luminance_sample_count += 1;
            if let Some(color) = normalized_color.as_deref() {
                let pixel = color.get(x, y);
                for channel in 0..3 {
                    channel_histograms[channel][usize::from(pixel[channel])] += 1;
                }
            }
            minimum_x = minimum_x.min(x);
            maximum_x = maximum_x.max(x);
            minimum_y = minimum_y.min(y);
            maximum_y = maximum_y.max(y);
        }
    }
    if luminance_sample_count < minimum_samples
        || maximum_x.saturating_sub(minimum_x) * MIN_SPATIAL_EXTENT_DENOMINATOR < width
        || maximum_y.saturating_sub(minimum_y) * MIN_SPATIAL_EXTENT_DENOMINATOR < height
    {
        return None;
    }
    let histogram_median = |counts: &[usize; 256], len: usize| -> u8 {
        let target = len / 2;
        let mut cumulative = 0usize;
        counts
            .iter()
            .position(|&count| {
                cumulative += count;
                cumulative > target
            })
            .unwrap_or(255) as u8
    };
    let paper_luminance = histogram_median(&luminance_histogram, luminance_sample_count);
    let paper_channels = normalized_color.as_ref().map(|_| {
        channel_histograms
            .each_ref()
            .map(|counts| histogram_median(counts, luminance_sample_count))
    });
    normalized_color
        .zip(paper_channels)
        .into_iter()
        .for_each(|(color, paper)| {
            if paper.iter().all(|&channel| channel >= 250) {
                return;
            }
            let paper_mean = paper.iter().map(|&channel| f64::from(channel)).sum::<f64>() / 3.0;
            let paper_chroma = paper.map(|channel| f64::from(channel) - paper_mean);
            let paper_chroma_norm = paper_chroma
                .iter()
                .map(|channel| channel * channel)
                .sum::<f64>()
                .sqrt();
            let channel_luts: [[u8; 256]; 3] = std::array::from_fn(|channel| {
                let divisor = f64::from(paper[channel]).max(1.0);
                std::array::from_fn(|value| {
                    (value as f64 * 255.0 / divisor).round().clamp(0.0, 255.0) as u8
                })
            });
            color.data_mut().par_chunks_mut(width * 3).for_each(|row| {
                for pixel in row.chunks_exact_mut(3) {
                    let pixel_mean =
                        pixel.iter().map(|&channel| f64::from(channel)).sum::<f64>() / 3.0;
                    let pixel_chroma = [
                        f64::from(pixel[0]) - pixel_mean,
                        f64::from(pixel[1]) - pixel_mean,
                        f64::from(pixel[2]) - pixel_mean,
                    ];
                    let pixel_chroma_norm = pixel_chroma
                        .iter()
                        .map(|channel| channel * channel)
                        .sum::<f64>()
                        .sqrt();
                    let neutral = pixel_chroma_norm <= 18.0;
                    let follows_paper_tint = paper_chroma_norm >= 8.0
                        && pixel_chroma_norm >= 8.0
                        && paper_chroma
                            .iter()
                            .zip(pixel_chroma)
                            .map(|(left, right)| left * right)
                            .sum::<f64>()
                            / (paper_chroma_norm * pixel_chroma_norm)
                            >= 0.82;
                    if !neutral && !follows_paper_tint {
                        continue;
                    }
                    for channel in 0..3 {
                        pixel[channel] = channel_luts[channel][usize::from(pixel[channel])];
                    }
                }
            });
        });
    // A shallow mark is a paper-field artifact only when it occupies material
    // page area. Sparse low-contrast marks may be faint or tiny foreground
    // text and must stay on the ordinary white-point curve.
    let shoulder_first = paper_luminance.saturating_sub(63);
    let shoulder_last = paper_luminance.saturating_sub(10);
    let shoulder_count = if shoulder_first <= shoulder_last {
        histogram[usize::from(shoulder_first)..=usize::from(shoulder_last)]
            .iter()
            .sum::<usize>()
    } else {
        0
    };
    let apply_paper_shoulder = shoulder_count
        .saturating_mul(MIN_MATERIAL_SHOULDER_COVERAGE_DENOMINATOR)
        >= sampled_outside;
    Some(PaperFieldLuminanceCalibration {
        paper_luminance,
        apply_paper_shoulder,
    })
}

#[cfg(test)]
fn paper_background_plausible(source: &GrayImage, model: &BackgroundModel) -> bool {
    let sample = source.downscale_to_fit(300, 300);
    paper_background_plausible_from_sample(&sample, model, None)
}

fn paper_background_plausible_from_sample(
    sample: &GrayImage,
    model: &BackgroundModel,
    surface_basis: Option<&SurfaceBasis>,
) -> bool {
    let sample_width = sample.width();
    let sample_height = sample.height();
    let mut modeled_luminance = Vec::with_capacity(sample_width * sample_height);
    let mut paper_like = 0usize;
    match model {
        BackgroundModel::Surface(coefficients) => {
            let owned_basis;
            let (x_basis, y_basis) = match surface_basis {
                Some(basis) if basis.x.len() == sample_width && basis.y.len() == sample_height => {
                    (&basis.x, &basis.y)
                }
                _ => {
                    owned_basis = SurfaceBasis::new(sample_width, sample_height);
                    (&owned_basis.x, &owned_basis.y)
                }
            };
            for (y, y_values) in y_basis.iter().enumerate() {
                let mut row_coefficients = [0.0; X_TERMS];
                for y_term in 0..Y_TERMS {
                    for x_term in 0..X_TERMS {
                        row_coefficients[x_term] +=
                            coefficients[y_term * X_TERMS + x_term] * y_values[y_term];
                    }
                }
                let sample_row = sample.row(y);
                for (x_values, &pixel) in x_basis.iter().zip(sample_row) {
                    let background = row_coefficients
                        .iter()
                        .zip(x_values)
                        .map(|(coefficient, basis)| coefficient * basis)
                        .sum::<f64>()
                        .clamp(0.0, 255.0);
                    modeled_luminance.push(background);
                    let pixel = f64::from(pixel);
                    if background >= MIN_PAPER_BACKGROUND_LUMINANCE
                        && pixel >= MIN_PAPER_BACKGROUND_LUMINANCE
                        && pixel + PAPER_MODEL_TOLERANCE >= background
                    {
                        paper_like += 1;
                    }
                }
            }
        }
        BackgroundModel::Reconstruction { image, floor } => {
            let floor = *floor;
            for y in 0..sample_height {
                let sy = source_coordinate(y, sample_height, image.height());
                let sample_row = sample.row(y);
                for (x, &pixel) in sample_row.iter().enumerate() {
                    let background = sample_bilinear(
                        image,
                        source_coordinate(x, sample_width, image.width()),
                        sy,
                    )
                    .max(floor)
                    .clamp(0.0, 255.0);
                    modeled_luminance.push(background);
                    let pixel = f64::from(pixel);
                    if background >= MIN_PAPER_BACKGROUND_LUMINANCE
                        && pixel >= MIN_PAPER_BACKGROUND_LUMINANCE
                        && pixel + PAPER_MODEL_TOLERANCE >= background
                    {
                        paper_like += 1;
                    }
                }
            }
        }
    }
    let background_floor = percentile(&mut modeled_luminance, 0.2);
    let paper_like_coverage = paper_like as f64 / modeled_luminance.len().max(1) as f64;
    background_floor >= MIN_PAPER_BACKGROUND_LUMINANCE
        && paper_like_coverage >= MIN_PAPER_LIKE_COVERAGE
}

fn conservative_luminance_levels(luminance: &GrayImage, source: &RgbImage) -> RgbImage {
    let Some((low, high)) = conservative_levels(luminance) else {
        return source.clone();
    };
    let width = source.width();
    let mut output = source.clone();
    output
        .data_mut()
        .par_chunks_mut(width * 3)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, target) in row.chunks_exact_mut(3).enumerate() {
                let source_pixel = [target[0], target[1], target[2]];
                let scaled =
                    conservative_rgb_pixel(source_pixel, f64::from(luminance.get(x, y)), low, high);
                target.copy_from_slice(&scaled);
            }
        });
    output
}

fn invert(image: &GrayImage) -> GrayImage {
    let mut output = image.clone();
    for value in output.data_mut() {
        *value = 255 - *value;
    }
    output
}

#[doc(hidden)]
pub fn fit_masked_surface_for_test(
    source: &GrayImage,
    candidate: &GrayImage,
    picture_mask: Option<&BinaryImage>,
) -> Option<SurfaceFit> {
    let surface_basis = SurfaceBasis::new(source.width(), source.height());
    fit_masked_surface_with_basis(source, candidate, picture_mask, &surface_basis)
}

fn fit_masked_surface_with_basis(
    source: &GrayImage,
    candidate: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    surface_basis: &SurfaceBasis,
) -> Option<SurfaceFit> {
    let mask = refined_surface_mask(source, candidate, picture_mask);
    let accepted = mask.iter().filter(|&&included| included).count();
    if accepted < SURFACE_TERMS * 2 {
        return None;
    }
    let mut robust_weights = vec![1.0; mask.len()];
    let mut coefficients = cholesky_solve_regularized(accumulate_surface_system(
        candidate,
        &mask,
        &robust_weights,
        surface_basis,
    ))?;
    for _ in 0..3 {
        update_huber_weights(
            candidate,
            &mask,
            surface_basis,
            &coefficients,
            &mut robust_weights,
        );
        coefficients = cholesky_solve_regularized(accumulate_surface_system(
            candidate,
            &mask,
            &robust_weights,
            surface_basis,
        ))?;
    }
    let mut residuals = surface_residuals(candidate, &mask, surface_basis, &coefficients);
    let median_absolute_residual = percentile(&mut residuals, 0.5);
    let p90_absolute_residual = percentile(&mut residuals, 0.9);
    let (minimum, maximum) = surface_range(surface_basis, &coefficients);
    let diagnostics = SurfaceDiagnostics {
        accepted_samples: accepted,
        median_absolute_residual,
        p90_absolute_residual,
        minimum,
        maximum,
    };
    validate_surface(diagnostics).then_some(SurfaceFit { coefficients, mask })
}

fn select_background_model(
    source: &GrayImage,
    candidate: GrayImage,
    surface_basis: &SurfaceBasis,
    fit: SurfaceFit,
    allow_reconstruction: bool,
) -> BackgroundModel {
    if !allow_reconstruction {
        return BackgroundModel::Surface(fit.coefficients);
    }
    let surface_residual = masked_model_residual(
        source,
        &fit.mask,
        surface_basis,
        Some(&fit.coefficients),
        None,
    );
    let reconstruction_residual =
        masked_model_residual(source, &fit.mask, surface_basis, None, Some(&candidate));
    if reconstruction_residual < surface_residual {
        reconstruction_fallback(candidate)
    } else {
        BackgroundModel::Surface(fit.coefficients)
    }
}

/// Removal condition: this frozen legacy solve exists only for
/// `normalize_illumination_for_layout`, whose output feeds split calibration
/// (`PageCalibration::estimate`, `detect_content_and_margins_calibrated_with_crop_authority`,
/// `otsu_threshold`, and `detect_text_axis` in `engine/render/document_analysis.rs`).
/// Delete it, and fold layout normalization onto `fit_masked_surface`, once split
/// calibration is re-derived against the Cholesky/IRLS model — the two differ in
/// mask refinement, in robust re-weighting and in solver, so merging them silently
/// would move every calibrated split. It shares only the deterministic symmetric
/// accumulator; the legacy mask and Gaussian solver remain frozen.
#[doc(hidden)]
pub fn fit_masked_surface_legacy_for_test(
    source: &GrayImage,
    candidate: &GrayImage,
) -> Option<Vec<f64>> {
    let surface_basis = SurfaceBasis::new(source.width(), source.height());
    fit_masked_surface_legacy_with_basis(source, candidate, &surface_basis)
}

fn fit_masked_surface_legacy_with_basis(
    source: &GrayImage,
    candidate: &GrayImage,
    surface_basis: &SurfaceBasis,
) -> Option<Vec<f64>> {
    let mask = source
        .data()
        .iter()
        .zip(candidate.data())
        .map(|(&original, &background)| original.saturating_add(18) >= background)
        .collect::<Vec<_>>();
    if mask.iter().filter(|&&included| included).count() < SURFACE_TERMS * 2 {
        return None;
    }
    let system = accumulate_surface_system(candidate, &mask, &vec![1.0; mask.len()], surface_basis);
    solve(system, SURFACE_TERMS)
}

fn refined_surface_mask(
    source: &GrayImage,
    candidate: &GrayImage,
    picture_mask: Option<&BinaryImage>,
) -> Vec<bool> {
    let mut mask = vec![false; source.width() * source.height()];
    mask.par_chunks_mut(source.width())
        .enumerate()
        .for_each(|(y, row)| {
            for (x, kept) in row.iter_mut().enumerate() {
                let picture = picture_mask.is_some_and(|pictures| {
                    let picture_x = if source.width() <= 1 {
                        0
                    } else {
                        x * pictures.width().saturating_sub(1) / (source.width() - 1)
                    };
                    let picture_y = if source.height() <= 1 {
                        0
                    } else {
                        y * pictures.height().saturating_sub(1) / (source.height() - 1)
                    };
                    pictures.get(picture_x, picture_y)
                });
                *kept = !picture && source.get(x, y).saturating_add(18) >= candidate.get(x, y);
            }
        });
    refine_line_mask(source, &mut mask, true, 3);
    refine_line_mask(source, &mut mask, false, 5);
    mask = erode_mask_3x3(&mask, source.width(), source.height());
    drop_sparse_lines(&mut mask, source.width(), source.height(), true);
    drop_sparse_lines(&mut mask, source.width(), source.height(), false);
    mask
}

fn refine_line_mask(source: &GrayImage, mask: &mut [bool], columns: bool, terms: usize) {
    let line_count = if columns {
        source.width()
    } else {
        source.height()
    };
    let line_length = if columns {
        source.height()
    } else {
        source.width()
    };
    let minimum_survivors = line_length.div_ceil(4);
    for line in 0..line_count {
        let samples = (0..line_length)
            .filter_map(|position| {
                let (x, y) = if columns {
                    (line, position)
                } else {
                    (position, line)
                };
                mask[y * source.width() + x].then_some((position, source.get(x, y)))
            })
            .collect::<Vec<_>>();
        if samples.len() < minimum_survivors.max(terms) {
            set_line(
                mask,
                source.width(),
                line_count,
                line_length,
                line,
                columns,
                false,
            );
            continue;
        }
        let Some(coefficients) = fit_line_polynomial(&samples, line_length, terms) else {
            set_line(
                mask,
                source.width(),
                line_count,
                line_length,
                line,
                columns,
                false,
            );
            continue;
        };
        for position in 0..line_length {
            let (x, y) = if columns {
                (line, position)
            } else {
                (position, line)
            };
            let index = y * source.width() + x;
            if mask[index]
                && f64::from(source.get(x, y)) + 30.0
                    < evaluate_line_polynomial(&coefficients, position, line_length)
            {
                mask[index] = false;
            }
        }
    }
}

fn set_line(
    mask: &mut [bool],
    width: usize,
    _line_count: usize,
    line_length: usize,
    line: usize,
    columns: bool,
    value: bool,
) {
    for position in 0..line_length {
        let (x, y) = if columns {
            (line, position)
        } else {
            (position, line)
        };
        mask[y * width + x] = value;
    }
}

fn fit_line_polynomial(
    samples: &[(usize, u8)],
    line_length: usize,
    terms: usize,
) -> Option<Vec<f64>> {
    let stride = terms + 1;
    let mut normal = vec![0.0; terms * stride];
    let mut powers = vec![1.0; terms];
    for &(position, value) in samples {
        let coordinate = normalized_coordinate(position, line_length);
        for power in 1..terms {
            powers[power] = powers[power - 1] * coordinate;
        }
        for row in 0..terms {
            let start = row * stride;
            for (accumulated, factor) in normal[start..start + terms].iter_mut().zip(&powers) {
                *accumulated += powers[row] * factor;
            }
            normal[start + terms] += powers[row] * f64::from(value);
        }
    }
    solve(normal, terms)
}

fn evaluate_line_polynomial(coefficients: &[f64], position: usize, length: usize) -> f64 {
    let coordinate = normalized_coordinate(position, length);
    coefficients
        .iter()
        .rev()
        .fold(0.0, |value, coefficient| value * coordinate + coefficient)
}

fn erode_mask_3x3(mask: &[bool], width: usize, height: usize) -> Vec<bool> {
    let mut eroded = vec![false; mask.len()];
    if width < 3 || height < 3 {
        return eroded;
    }
    eroded
        .par_chunks_mut(width)
        .enumerate()
        .skip(1)
        .take(height - 2)
        .for_each(|(y, row)| {
            for (x, kept) in row.iter_mut().enumerate().skip(1).take(width - 2) {
                *kept = (y - 1..=y + 1).all(|sample_y| {
                    (x - 1..=x + 1).all(|sample_x| mask[sample_y * width + sample_x])
                });
            }
        });
    eroded
}

fn drop_sparse_lines(mask: &mut [bool], width: usize, height: usize, columns: bool) {
    let line_count = if columns { width } else { height };
    let line_length = if columns { height } else { width };
    let minimum_survivors = line_length.div_ceil(4);
    for line in 0..line_count {
        let survivors = (0..line_length)
            .filter(|&position| {
                let (x, y) = if columns {
                    (line, position)
                } else {
                    (position, line)
                };
                mask[y * width + x]
            })
            .count();
        if survivors < minimum_survivors {
            set_line(mask, width, line_count, line_length, line, columns, false);
        }
    }
}

fn row_surface_coefficients(coefficients: &[f64], y_values: &[f64; Y_TERMS]) -> [f64; X_TERMS] {
    let mut row = [0.0f64; X_TERMS];
    for (j, &yv) in y_values.iter().enumerate() {
        let coeff_row = &coefficients[j * X_TERMS..(j + 1) * X_TERMS];
        for i in 0..X_TERMS {
            row[i] += coeff_row[i] * yv;
        }
    }
    row
}

#[inline]
fn eval_row_surface(row_coeffs: &[f64; X_TERMS], x_values: &[f64; X_TERMS]) -> f64 {
    let mut sum = 0.0;
    for i in 0..X_TERMS {
        sum += row_coeffs[i] * x_values[i];
    }
    sum
}

fn update_huber_weights(
    target: &GrayImage,
    mask: &[bool],
    surface_basis: &SurfaceBasis,
    coefficients: &[f64],
    weights: &mut [f64],
) {
    const HUBER_DELTA: f64 = 10.0;
    weights
        .par_chunks_mut(target.width())
        .zip(mask.par_chunks(target.width()))
        .zip(target.data().par_chunks(target.width()))
        .enumerate()
        .for_each(|(y, ((weight_row, mask_row), target_row))| {
            let row_coeffs = row_surface_coefficients(coefficients, &surface_basis.y[y]);
            let x_basis = &surface_basis.x;
            for x in 0..target.width() {
                if !mask_row[x] {
                    weight_row[x] = 0.0;
                    continue;
                }
                let residual =
                    (eval_row_surface(&row_coeffs, &x_basis[x]) - f64::from(target_row[x])).abs();
                weight_row[x] = if residual <= HUBER_DELTA {
                    1.0
                } else {
                    HUBER_DELTA / residual
                };
            }
        });
}

fn masked_model_residual(
    source: &GrayImage,
    mask: &[bool],
    surface_basis: &SurfaceBasis,
    coefficients: Option<&[f64]>,
    reconstruction: Option<&GrayImage>,
) -> f64 {
    let mut residual_sum = 0.0;
    let mut count = 0usize;
    let width = source.width();
    let source_data = source.data();
    match coefficients {
        Some(coefficients) => {
            let x_basis = &surface_basis.x;
            for y in 0..source.height() {
                let row_coeffs = row_surface_coefficients(coefficients, &surface_basis.y[y]);
                let row_offset = y * width;
                for (x, x_values) in x_basis.iter().enumerate().take(width) {
                    let index = row_offset + x;
                    if !mask[index] {
                        continue;
                    }
                    let model_value = eval_row_surface(&row_coeffs, x_values);
                    residual_sum += (model_value - f64::from(source_data[index])).abs();
                    count += 1;
                }
            }
        }
        None => {
            let reconstruction_data = reconstruction.expect("model candidate is required").data();
            for ((&included, &model_val), &source_val) in mask
                .iter()
                .zip(reconstruction_data.iter())
                .zip(source_data.iter())
            {
                if !included {
                    continue;
                }
                residual_sum += (f64::from(model_val) - f64::from(source_val)).abs();
                count += 1;
            }
        }
    }
    residual_sum / count.max(1) as f64
}

/// One flat allocation for the whole normal system: row-major, `SURFACE_TERMS` rows of
/// `SURFACE_STRIDE` columns, with the right-hand side living in the last column.
const SURFACE_STRIDE: usize = SURFACE_TERMS + 1;
const SURFACE_SYSTEM_LEN: usize = SURFACE_TERMS * SURFACE_STRIDE;

/// Accumulates the weighted normal equations for the tensor Chebyshev surface.
///
/// Exploits the Kronecker factorization `phi_{j,i}(x, y) = T_j(y) * T_i(x)`:
/// each row accumulates only an `X_TERMS x X_TERMS` Gram matrix (`36` FMAs per
/// pixel instead of `820`) and an `X_TERMS` right-hand side, then projects the
/// row summary across `Y_TERMS` once per row. Ordered row reduction preserves
/// determinism regardless of Rayon thread count.
fn accumulate_surface_system(
    target: &GrayImage,
    mask: &[bool],
    robust_weights: &[f64],
    surface_basis: &SurfaceBasis,
) -> Vec<f64> {
    debug_assert_eq!(target.data().len(), mask.len());
    debug_assert_eq!(mask.len(), robust_weights.len());
    let width = target.width();
    let height = target.height();
    let mut system = vec![0.0; SURFACE_SYSTEM_LEN];
    if width == 0 || height == 0 {
        return system;
    }
    let border_x = width / 30;
    let x_basis = &surface_basis.x;
    let row_summaries: Vec<([[f64; X_TERMS]; X_TERMS], [f64; X_TERMS])> = target
        .data()
        .par_chunks(width)
        .zip(mask.par_chunks(width))
        .zip(robust_weights.par_chunks(width))
        .map(|((target_row, mask_row), weight_row)| {
            let mut gx = [[0.0f64; X_TERMS]; X_TERMS];
            let mut bx = [0.0f64; X_TERMS];
            for x in 0..width {
                if !mask_row[x] {
                    continue;
                }
                let border_weight = if x < border_x || x + border_x >= width {
                    0.4
                } else {
                    1.0
                };
                let sample_weight = border_weight * weight_row[x];
                let xv = &x_basis[x];
                let weighted_target = sample_weight * f64::from(target_row[x]);
                for i1 in 0..X_TERMS {
                    let w_xi = sample_weight * xv[i1];
                    add_scaled_f64_slice(&mut gx[i1][..=i1], &xv[..=i1], w_xi);
                    bx[i1] += weighted_target * xv[i1];
                }
            }
            #[allow(clippy::needless_range_loop)]
            for i1 in 0..X_TERMS {
                for i2 in 0..i1 {
                    gx[i2][i1] = gx[i1][i2];
                }
            }
            (gx, bx)
        })
        .collect();

    for (y, (gx, bx)) in row_summaries.iter().enumerate() {
        let yv = &surface_basis.y[y];
        for j1 in 0..Y_TERMS {
            let y1 = yv[j1];
            for i1 in 0..X_TERMS {
                let row = j1 * X_TERMS + i1;
                let slots = &mut system[row * SURFACE_STRIDE..(row + 1) * SURFACE_STRIDE];
                slots[SURFACE_TERMS] += y1 * bx[i1];
                let gx_row = &gx[i1];
                for (j2, &y2) in yv.iter().enumerate().take(j1) {
                    let y12 = y1 * y2;
                    let col_base = j2 * X_TERMS;
                    add_scaled_f64_slice(&mut slots[col_base..col_base + X_TERMS], gx_row, y12);
                }
                let y11 = y1 * y1;
                let col_base = j1 * X_TERMS;
                add_scaled_f64_slice(&mut slots[col_base..col_base + i1 + 1], &gx_row[..=i1], y11);
            }
        }
    }
    for row in 0..SURFACE_TERMS {
        for column in 0..row {
            system[column * SURFACE_STRIDE + row] = system[row * SURFACE_STRIDE + column];
        }
    }
    system
}

#[inline]
fn add_scaled_f64_slice(dst: &mut [f64], src: &[f64], scale: f64) {
    debug_assert_eq!(dst.len(), src.len());
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f64x2_add, f64x2_mul, f64x2_splat, v128, v128_load, v128_store};
        let len = dst.len();
        let d_ptr = dst.as_mut_ptr();
        let s_ptr = src.as_ptr();
        let v_scale = f64x2_splat(scale);
        let mut i = 0usize;
        // SAFETY: `dst.len() == src.len() == len`; every `i + 8 <= len` /
        // `i + 2 <= len` stays within both slices. Each lane performs exact
        // IEEE-754 `dst[k] + src[k] * scale` without FMA, matching scalar.
        unsafe {
            while i + 8 <= len {
                for off in [0usize, 2, 4, 6] {
                    let dp = d_ptr.add(i + off).cast::<v128>();
                    let sp = s_ptr.add(i + off).cast::<v128>();
                    v128_store(
                        dp,
                        f64x2_add(v128_load(dp), f64x2_mul(v_scale, v128_load(sp))),
                    );
                }
                i += 8;
            }
            while i + 2 <= len {
                let dp = d_ptr.add(i).cast::<v128>();
                let sp = s_ptr.add(i).cast::<v128>();
                v128_store(
                    dp,
                    f64x2_add(v128_load(dp), f64x2_mul(v_scale, v128_load(sp))),
                );
                i += 2;
            }
        }
        if i < len {
            dst[i] += scale * src[i];
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_f64, vst1q_f64};
        let len = dst.len();
        let d_ptr = dst.as_mut_ptr();
        let s_ptr = src.as_ptr();
        let mut i = 0usize;
        // SAFETY: `dst.len() == src.len() == len`; every `i + 8 <= len` /
        // `i + 2 <= len` stays within both slices. Each lane performs exact
        // IEEE-754 `dst[k] + scale * src[k]` without FMA, matching scalar.
        unsafe {
            let v_scale = vdupq_n_f64(scale);
            while i + 8 <= len {
                for off in [0usize, 2, 4, 6] {
                    let dp = d_ptr.add(i.wrapping_add(off));
                    let sp = s_ptr.add(i.wrapping_add(off));
                    vst1q_f64(
                        dp,
                        vaddq_f64(vld1q_f64(dp), vmulq_f64(v_scale, vld1q_f64(sp))),
                    );
                }
                i = i.wrapping_add(8);
            }
            while i + 2 <= len {
                let dp = d_ptr.add(i);
                let sp = s_ptr.add(i);
                vst1q_f64(
                    dp,
                    vaddq_f64(vld1q_f64(dp), vmulq_f64(v_scale, vld1q_f64(sp))),
                );
                i = i.wrapping_add(2);
            }
        }
        if i < len {
            dst[i] += scale * src[i];
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut i = 0usize;
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = add_scaled_f64_slice_avx2(dst, src, scale);
            }
        }
        for (accumulated, &factor) in dst[i..].iter_mut().zip(&src[i..]) {
            *accumulated += scale * factor;
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    for (accumulated, &factor) in dst.iter_mut().zip(src) {
        *accumulated += scale * factor;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_scaled_f64_slice_avx2(dst: &mut [f64], src: &[f64], scale: f64) -> usize {
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_storeu_pd,
    };
    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let v_scale = _mm256_set1_pd(scale);
    let mut i = 0usize;
    while i + 16 <= len {
        for off in [0usize, 4, 8, 12] {
            let dp = d_ptr.add(i.wrapping_add(off));
            let sp = s_ptr.add(i.wrapping_add(off));
            _mm256_storeu_pd(
                dp,
                _mm256_add_pd(
                    _mm256_loadu_pd(dp),
                    _mm256_mul_pd(v_scale, _mm256_loadu_pd(sp)),
                ),
            );
        }
        i = i.wrapping_add(16);
    }
    while i + 4 <= len {
        let dp = d_ptr.add(i);
        let sp = s_ptr.add(i);
        _mm256_storeu_pd(
            dp,
            _mm256_add_pd(
                _mm256_loadu_pd(dp),
                _mm256_mul_pd(v_scale, _mm256_loadu_pd(sp)),
            ),
        );
        i = i.wrapping_add(4);
    }
    i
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
fn reference_normalize_surface_row(
    source_row: &[u8],
    x_basis: &[[f64; X_TERMS]],
    row_coefficients: &[f64; X_TERMS],
    white_target: f64,
) -> Vec<u8> {
    source_row
        .iter()
        .enumerate()
        .map(|(x, &sample)| {
            let b = &x_basis[x];
            let mut sum = 0.0;
            for term in 0..X_TERMS {
                sum += row_coefficients[term] * b[term];
            }
            let background = sum.clamp(32.0, 255.0);
            (f64::from(sample) * white_target / background)
                .round()
                .clamp(0.0, 255.0) as u8
        })
        .collect()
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
    fn check_bytes(case_id: usize, actual: &[u8], expected: &[u8]) -> Result<(), (usize, usize)> {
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

    let mut case_id = 0usize;

    // Case 1: lane witness with constant background 64, white target 128, and
    // samples [32, 64, 255] -> expected [64, 128, 255] (tests lane 0, lane 1, and odd tail).
    {
        case_id += 1;
        let witness_basis = precompute_chebyshev::<X_TERMS>(3);
        let witness_basis_soa = transpose_chebyshev(&witness_basis);
        let witness_coeffs = [64.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let witness_source = [32u8, 64, 255];
        let mut witness_output = [0u8; 3];
        normalize_surface_row(
            &mut witness_output,
            &witness_source,
            &witness_basis_soa,
            &witness_coeffs,
            128.0,
        );
        let witness_reference = reference_normalize_surface_row(
            &witness_source,
            &witness_basis,
            &witness_coeffs,
            128.0,
        );
        check_bytes(case_id, &witness_reference, &[64, 128, 255])?;
        check_bytes(case_id, &witness_output, &[64, 128, 255])?;
    }

    let surface_regimes: [([f64; X_TERMS], f64); 3] = [
        // Interior background with rounding and output clipping across unequal samples.
        (
            [180.25, -42.5, 19.75, -11.125, 7.5, -4.25, 2.75, -1.5],
            255.0,
        ),
        // Low background clamp (< 32.0).
        ([12.0, -8.5, 4.25, -2.0, 1.5, -0.75, 0.5, -0.25], 240.0),
        // High background clamp (> 255.0).
        ([290.0, 35.5, -12.25, 6.0, -3.5, 2.25, -1.0, 0.5], 255.0),
    ];

    for width in [1usize, 2, 3, 7, 8, 9] {
        let x_basis = precompute_chebyshev::<X_TERMS>(width);
        let x_basis_soa = transpose_chebyshev(&x_basis);
        let source_row: Vec<u8> = (0..width).map(|x| ((x * 53 + 19) % 256) as u8).collect();
        let mut actual_row = vec![0u8; width];
        for &(row_coefficients, white_target) in &surface_regimes {
            case_id += 1;
            actual_row.fill(0);
            normalize_surface_row(
                &mut actual_row,
                &source_row,
                &x_basis_soa,
                &row_coefficients,
                white_target,
            );
            let expected_row = reference_normalize_surface_row(
                &source_row,
                &x_basis,
                &row_coefficients,
                white_target,
            );
            check_bytes(case_id, &actual_row, &expected_row)?;
        }
    }

    for width in [1usize, 2, 3, 7, 8, 9] {
        let initial_dst: Vec<f64> = (0..width)
            .map(|k| ((k as f64) + 1.0) * 1.125 - 3.7)
            .collect();
        let src: Vec<f64> = (0..width)
            .map(|k| ((k as f64) + 2.0) * 0.65 * if k % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        for scale in [1.3, -0.7] {
            case_id += 1;
            let mut actual = initial_dst.clone();
            add_scaled_f64_slice(&mut actual, &src, scale);
            let expected: Vec<f64> = initial_dst
                .iter()
                .zip(&src)
                .map(|(&dst_value, &src_value)| dst_value + scale * src_value)
                .collect();
            if let Some(index) =
                actual
                    .iter()
                    .zip(&expected)
                    .position(|(actual_value, expected_value)| {
                        actual_value.to_bits() != expected_value.to_bits()
                    })
            {
                return Err((case_id, index));
            }
        }
    }

    Ok(())
}

fn surface_residuals(
    target: &GrayImage,
    mask: &[bool],
    surface_basis: &SurfaceBasis,
    coefficients: &[f64],
) -> Vec<f64> {
    let mut residuals = Vec::new();
    let width = target.width();
    let x_basis = &surface_basis.x;
    for y in 0..target.height() {
        let row_coeffs = row_surface_coefficients(coefficients, &surface_basis.y[y]);
        let row_offset = y * width;
        for (x, x_values) in x_basis.iter().enumerate().take(width) {
            let index = row_offset + x;
            if mask[index] {
                residuals.push(
                    (eval_row_surface(&row_coeffs, x_values) - f64::from(target.data()[index]))
                        .abs(),
                );
            }
        }
    }
    residuals
}

fn surface_range(surface_basis: &SurfaceBasis, coefficients: &[f64]) -> (f64, f64) {
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    let x_basis = &surface_basis.x;
    for y_values in &surface_basis.y {
        let row_coeffs = row_surface_coefficients(coefficients, y_values);
        for x_values in x_basis {
            let value = eval_row_surface(&row_coeffs, x_values);
            minimum = minimum.min(value);
            maximum = maximum.max(value);
        }
    }
    (minimum, maximum)
}

fn validate_surface(diagnostics: SurfaceDiagnostics) -> bool {
    diagnostics.accepted_samples >= SURFACE_TERMS * 2
        && diagnostics.median_absolute_residual.is_finite()
        && diagnostics.p90_absolute_residual.is_finite()
        && diagnostics.minimum.is_finite()
        && diagnostics.maximum.is_finite()
        && diagnostics.p90_absolute_residual <= 32.0
        && diagnostics.minimum >= 1.0
        && diagnostics.maximum <= 320.0
        && diagnostics.maximum - diagnostics.minimum <= 255.0
}

fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return f64::INFINITY;
    }
    values.sort_unstable_by(f64::total_cmp);
    let position = (values.len() - 1) as f64 * fraction;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    if lower == upper {
        values[lower]
    } else {
        values[lower] * (upper as f64 - position) + values[upper] * (position - lower as f64)
    }
}

fn robust_image_percentile(image: &GrayImage, fraction: f64) -> f64 {
    let visible_pixels = (image.width() as u64).saturating_mul(image.height() as u64);
    if visible_pixels == 0 {
        return 255.0;
    }
    let histogram = image.histogram();
    let target = (visible_pixels.saturating_sub(1) as f64 * fraction).round() as u64;
    let mut cumulative = 0u64;
    for (value, count) in histogram.into_iter().enumerate() {
        cumulative += count;
        if cumulative > target {
            return value as f64;
        }
    }
    255.0
}

fn cholesky_solve_regularized(mut system: Vec<f64>) -> Option<Vec<f64>> {
    const SIZE: usize = SURFACE_TERMS;
    let trace = (0..SIZE)
        .map(|index| system[index * SURFACE_STRIDE + index])
        .sum::<f64>();
    let regularization = 1e-4 * trace / SIZE as f64;
    for index in 0..SIZE {
        system[index * SURFACE_STRIDE + index] += regularization;
    }
    let mut lower = vec![0.0; SIZE * SIZE];
    for row in 0..SIZE {
        for column in 0..=row {
            let previous = (0..column)
                .map(|index| lower[row * SIZE + index] * lower[column * SIZE + index])
                .sum::<f64>();
            if row == column {
                let diagonal = system[row * SURFACE_STRIDE + row] - previous;
                if !diagonal.is_finite() || diagonal <= 1e-12 {
                    return None;
                }
                lower[row * SIZE + column] = diagonal.sqrt();
            } else {
                lower[row * SIZE + column] = (system[row * SURFACE_STRIDE + column] - previous)
                    / lower[column * SIZE + column];
            }
        }
    }
    let mut intermediate = [0.0; SIZE];
    for row in 0..SIZE {
        let previous = (0..row)
            .map(|column| lower[row * SIZE + column] * intermediate[column])
            .sum::<f64>();
        intermediate[row] =
            (system[row * SURFACE_STRIDE + SURFACE_TERMS] - previous) / lower[row * SIZE + row];
    }
    let mut solution = vec![0.0; SIZE];
    for row in (0..SIZE).rev() {
        let previous = (row + 1..SIZE)
            .map(|column| lower[column * SIZE + row] * solution[column])
            .sum::<f64>();
        solution[row] = (intermediate[row] - previous) / lower[row * SIZE + row];
    }
    solution
        .iter()
        .all(|value| value.is_finite())
        .then_some(solution)
}

fn source_coordinate(value: usize, source_length: usize, target_length: usize) -> f64 {
    if source_length <= 1 || target_length <= 1 {
        0.0
    } else {
        value as f64 * (target_length - 1) as f64 / (source_length - 1) as f64
    }
}

fn sample_bilinear(image: &GrayImage, x: f64, y: f64) -> f64 {
    let x0 = x.floor().clamp(0.0, image.width().saturating_sub(1) as f64) as usize;
    let y0 = y
        .floor()
        .clamp(0.0, image.height().saturating_sub(1) as f64) as usize;
    let x1 = (x0 + 1).min(image.width().saturating_sub(1));
    let y1 = (y0 + 1).min(image.height().saturating_sub(1));
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let top = f64::from(image.get(x0, y0)) * (1.0 - fx) + f64::from(image.get(x1, y0)) * fx;
    let bottom = f64::from(image.get(x0, y1)) * (1.0 - fx) + f64::from(image.get(x1, y1)) * fx;
    top * (1.0 - fy) + bottom * fy
}

fn normalized_coordinate(value: usize, length: usize) -> f64 {
    if length <= 1 {
        0.0
    } else {
        2.0 * value as f64 / (length - 1) as f64 - 1.0
    }
}
fn chebyshev_basis<const TERMS: usize>(value: f64) -> [f64; TERMS] {
    let mut result = [0.0; TERMS];
    if TERMS > 0 {
        result[0] = 1.0;
    }
    if TERMS > 1 {
        result[1] = value;
    }
    for index in 2..TERMS {
        result[index] = 2.0 * value * result[index - 1] - result[index - 2];
    }
    result
}

fn precompute_chebyshev<const TERMS: usize>(length: usize) -> Vec<[f64; TERMS]> {
    (0..length)
        .map(|value| chebyshev_basis(normalized_coordinate(value, length)))
        .collect()
}

fn transpose_chebyshev<const TERMS: usize>(basis: &[[f64; TERMS]]) -> [Vec<f64>; TERMS] {
    let mut columns = [const { Vec::new() }; TERMS];
    for term in 0..TERMS {
        let mut col = Vec::with_capacity(basis.len());
        for entry in basis {
            col.push(entry[term]);
        }
        columns[term] = col;
    }
    columns
}

/// Gauss-Jordan with partial pivoting over a row-major augmented matrix of `size` rows
/// and `size + 1` columns, the right-hand side in the last column.
fn solve(mut matrix: Vec<f64>, size: usize) -> Option<Vec<f64>> {
    let stride = size + 1;
    for pivot in 0..size {
        let best = (pivot..size).max_by(|&a, &b| {
            matrix[a * stride + pivot]
                .abs()
                .total_cmp(&matrix[b * stride + pivot].abs())
        })?;
        if matrix[best * stride + pivot].abs() < 1e-9 {
            return None;
        }
        for column in 0..stride {
            matrix.swap(pivot * stride + column, best * stride + column);
        }
        let divisor = matrix[pivot * stride + pivot];
        for column in pivot..stride {
            matrix[pivot * stride + column] /= divisor;
        }
        for row in 0..size {
            if row == pivot {
                continue;
            }
            let factor = matrix[row * stride + pivot];
            for column in pivot..stride {
                matrix[row * stride + column] -= factor * matrix[pivot * stride + column];
            }
        }
    }
    Some((0..size).map(|row| matrix[row * stride + size]).collect())
}

// Exact quadratic Savitzky-Golay rational kernels for radii 2, 3, and 4.
// Every denominator is odd, so no integer weighted sum can fall on a half-integer
// tie and nearest-integer rounding matches IEEE-754 `(sum / weight_sum).round()`
// bit-for-bit across all 8-bit inputs.
const SAVGOL_R2_WEIGHTS: [i32; 5] = [-3, 12, 17, 12, -3];
const SAVGOL_R2_DENOM: i32 = 35;
const SAVGOL_R2_MUL: u32 = 29_960;
const SAVGOL_R2_SHIFT: i32 = 20;
const SAVGOL_R3_WEIGHTS: [i32; 7] = [-2, 3, 6, 7, 6, 3, -2];
const SAVGOL_R3_DENOM: i32 = 21;
const SAVGOL_R3_MUL: u32 = 49_933;
const SAVGOL_R3_SHIFT: i32 = 20;
const SAVGOL_R4_WEIGHTS: [i32; 9] = [-21, 14, 39, 54, 59, 54, 39, 14, -21];
const SAVGOL_R4_DENOM: i32 = 231;
const SAVGOL_R4_MUL: u32 = 72_629;
const SAVGOL_R4_SHIFT: i32 = 24;

#[inline(always)]
fn round_div_clamp_u8<const DENOM: i32, const MUL: u32, const SHIFT: i32>(sum: i32) -> u8 {
    let cap = 255 * DENOM + DENOM / 2;
    let clamped = sum.max(0).wrapping_add(DENOM / 2).min(cap) as u32;
    ((clamped.wrapping_mul(MUL)) >> SHIFT).min(255) as u8
}

/// Evaluates one symmetric Savitzky-Golay pass across `len` output bytes reading
/// from `TAPS` aligned/unaligned input slices of length `>= len`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn savgol_taps_slice<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    taps: [&[u8]; TAPS],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    use std::arch::aarch64::*;
    let len = dst.len();
    let simd_len = len & !15;
    let half = DENOM / 2;
    let cap = 255 * DENOM + half;
    let center_w = weights[RADIUS];

    if simd_len > 0 {
        // SAFETY: `taps[k].len() >= len >= simd_len`, `dst.len() == len`, and aarch64 has NEON.
        unsafe {
            let zero32 = vdupq_n_s32(0);
            let half32 = vdupq_n_s32(half);
            let cap32 = vdupq_n_s32(cap);
            let mul32 = vdupq_n_u32(MUL);
            let max_u8 = vdupq_n_u32(255);
            let cw16 = vdup_n_s16(center_w as i16);
            let mut x = 0usize;
            while x < simd_len {
                let c_u8 = vld1q_u8(taps[RADIUS].as_ptr().add(x));
                let c_lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(c_u8)));
                let c_hi = vreinterpretq_s16_u16(vmovl_high_u8(c_u8));
                let mut a0 = vmull_s16(vget_low_s16(c_lo), cw16);
                let mut a1 = vmull_high_s16(c_lo, vcombine_s16(cw16, cw16));
                let mut a2 = vmull_s16(vget_low_s16(c_hi), cw16);
                let mut a3 = vmull_high_s16(c_hi, vcombine_s16(cw16, cw16));
                for offset in 1..=RADIUS {
                    let w16 = vdup_n_s16(weights[RADIUS - offset] as i16);
                    let w16q = vcombine_s16(w16, w16);
                    let l_u8 = vld1q_u8(taps[RADIUS - offset].as_ptr().add(x));
                    let r_u8 = vld1q_u8(taps[RADIUS + offset].as_ptr().add(x));
                    let s_lo =
                        vreinterpretq_s16_u16(vaddl_u8(vget_low_u8(l_u8), vget_low_u8(r_u8)));
                    let s_hi = vreinterpretq_s16_u16(vaddl_high_u8(l_u8, r_u8));
                    a0 = vmlal_s16(a0, vget_low_s16(s_lo), w16);
                    a1 = vmlal_high_s16(a1, s_lo, w16q);
                    a2 = vmlal_s16(a2, vget_low_s16(s_hi), w16);
                    a3 = vmlal_high_s16(a3, s_hi, w16q);
                }
                let q0 = vminq_u32(
                    vshrq_n_u32::<SHIFT>(vmulq_u32(
                        vreinterpretq_u32_s32(vminq_s32(
                            vaddq_s32(vmaxq_s32(a0, zero32), half32),
                            cap32,
                        )),
                        mul32,
                    )),
                    max_u8,
                );
                let q1 = vminq_u32(
                    vshrq_n_u32::<SHIFT>(vmulq_u32(
                        vreinterpretq_u32_s32(vminq_s32(
                            vaddq_s32(vmaxq_s32(a1, zero32), half32),
                            cap32,
                        )),
                        mul32,
                    )),
                    max_u8,
                );
                let q2 = vminq_u32(
                    vshrq_n_u32::<SHIFT>(vmulq_u32(
                        vreinterpretq_u32_s32(vminq_s32(
                            vaddq_s32(vmaxq_s32(a2, zero32), half32),
                            cap32,
                        )),
                        mul32,
                    )),
                    max_u8,
                );
                let q3 = vminq_u32(
                    vshrq_n_u32::<SHIFT>(vmulq_u32(
                        vreinterpretq_u32_s32(vminq_s32(
                            vaddq_s32(vmaxq_s32(a3, zero32), half32),
                            cap32,
                        )),
                        mul32,
                    )),
                    max_u8,
                );
                let lo16 = vcombine_u16(vmovn_u32(q0), vmovn_u32(q1));
                let hi16 = vcombine_u16(vmovn_u32(q2), vmovn_u32(q3));
                vst1q_u8(
                    dst.as_mut_ptr().add(x),
                    vcombine_u8(vmovn_u16(lo16), vmovn_u16(hi16)),
                );
                x = x.wrapping_add(16);
            }
        }
    }
    for x in simd_len..len {
        let mut sum = center_w.wrapping_mul(i32::from(taps[RADIUS][x]));
        for offset in 1..=RADIUS {
            let pair = i32::from(taps[RADIUS - offset][x])
                .wrapping_add(i32::from(taps[RADIUS + offset][x]));
            sum = sum.wrapping_add(weights[RADIUS - offset].wrapping_mul(pair));
        }
        dst[x] = round_div_clamp_u8::<DENOM, MUL, SHIFT>(sum);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn savgol_taps_slice_avx2<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    taps: [&[u8]; TAPS],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    use std::arch::x86_64::*;
    let len = dst.len();
    let simd_len = len & !15;
    let half = DENOM / 2;
    let cap = 255 * DENOM + half;
    let center_w = weights[RADIUS];

    let zero32 = _mm256_setzero_si256();
    let half32 = _mm256_set1_epi32(half);
    let cap32 = _mm256_set1_epi32(cap);
    let mul32 = _mm256_set1_epi32(MUL as i32);
    let max_u8 = _mm256_set1_epi32(255);
    let cw32 = _mm256_set1_epi32(center_w);

    let mut x = 0usize;
    while x < simd_len {
        let c_lo = _mm256_cvtepu8_epi32(_mm_loadl_epi64(taps[RADIUS].as_ptr().add(x).cast()));
        let c_hi = _mm256_cvtepu8_epi32(_mm_loadl_epi64(taps[RADIUS].as_ptr().add(x + 8).cast()));
        let mut a0 = _mm256_mullo_epi32(c_lo, cw32);
        let mut a1 = _mm256_mullo_epi32(c_hi, cw32);
        for offset in 1..=RADIUS {
            let w32 = _mm256_set1_epi32(weights[RADIUS - offset]);
            let l_lo = _mm256_cvtepu8_epi32(_mm_loadl_epi64(
                taps[RADIUS - offset].as_ptr().add(x).cast(),
            ));
            let r_lo = _mm256_cvtepu8_epi32(_mm_loadl_epi64(
                taps[RADIUS + offset].as_ptr().add(x).cast(),
            ));
            let l_hi = _mm256_cvtepu8_epi32(_mm_loadl_epi64(
                taps[RADIUS - offset].as_ptr().add(x + 8).cast(),
            ));
            let r_hi = _mm256_cvtepu8_epi32(_mm_loadl_epi64(
                taps[RADIUS + offset].as_ptr().add(x + 8).cast(),
            ));
            a0 = _mm256_add_epi32(a0, _mm256_mullo_epi32(_mm256_add_epi32(l_lo, r_lo), w32));
            a1 = _mm256_add_epi32(a1, _mm256_mullo_epi32(_mm256_add_epi32(l_hi, r_hi), w32));
        }
        let c0 = _mm256_min_epi32(
            _mm256_add_epi32(_mm256_max_epi32(a0, zero32), half32),
            cap32,
        );
        let c1 = _mm256_min_epi32(
            _mm256_add_epi32(_mm256_max_epi32(a1, zero32), half32),
            cap32,
        );
        let q0 = _mm256_min_epi32(
            _mm256_srli_epi32::<SHIFT>(_mm256_mullo_epi32(c0, mul32)),
            max_u8,
        );
        let q1 = _mm256_min_epi32(
            _mm256_srli_epi32::<SHIFT>(_mm256_mullo_epi32(c1, mul32)),
            max_u8,
        );
        let p16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(q0, q1));
        let p8 = _mm_packus_epi16(
            _mm256_castsi256_si128(p16),
            _mm256_extracti128_si256::<1>(p16),
        );
        _mm_storeu_si128(dst.as_mut_ptr().add(x).cast(), p8);
        x = x.wrapping_add(16);
    }
    for x in simd_len..len {
        let mut sum = center_w.wrapping_mul(i32::from(taps[RADIUS][x]));
        for offset in 1..=RADIUS {
            let pair = i32::from(taps[RADIUS - offset][x])
                .wrapping_add(i32::from(taps[RADIUS + offset][x]));
            sum = sum.wrapping_add(weights[RADIUS - offset].wrapping_mul(pair));
        }
        dst[x] = round_div_clamp_u8::<DENOM, MUL, SHIFT>(sum);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn savgol_taps_slice<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    taps: [&[u8]; TAPS],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    if std::arch::is_x86_feature_detected!("avx2") && dst.len() >= 16 {
        // SAFETY: AVX2 checked dynamically above.
        unsafe { savgol_taps_slice_avx2::<RADIUS, TAPS, DENOM, MUL, SHIFT>(taps, weights, dst) };
        return;
    }
    savgol_taps_slice_scalar::<RADIUS, TAPS, DENOM, MUL, SHIFT>(taps, weights, dst);
}

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "neon"),
    target_arch = "x86_64"
)))]
#[inline]
fn savgol_taps_slice<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    taps: [&[u8]; TAPS],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    savgol_taps_slice_scalar::<RADIUS, TAPS, DENOM, MUL, SHIFT>(taps, weights, dst);
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
#[inline]
fn savgol_taps_slice_scalar<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    taps: [&[u8]; TAPS],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    let center_w = weights[RADIUS];
    for (x, target) in dst.iter_mut().enumerate() {
        let mut sum = center_w.wrapping_mul(i32::from(taps[RADIUS][x]));
        for offset in 1..=RADIUS {
            let pair = i32::from(taps[RADIUS - offset][x])
                .wrapping_add(i32::from(taps[RADIUS + offset][x]));
            sum = sum.wrapping_add(weights[RADIUS - offset].wrapping_mul(pair));
        }
        *target = round_div_clamp_u8::<DENOM, MUL, SHIFT>(sum);
    }
}

#[inline]
fn savgol_horizontal_row<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    source_row: &[u8],
    weights: [i32; TAPS],
    dst: &mut [u8],
) {
    let width = source_row.len();
    let interior_start = RADIUS.min(width);
    let interior_end = width.saturating_sub(RADIUS);
    let right_start = interior_end.max(interior_start);

    let convolve_clamped = |x: usize| -> u8 {
        let mut sum = 0i32;
        for (index, &weight) in weights.iter().enumerate() {
            let offset = index as isize - RADIUS as isize;
            let sx = x.saturating_add_signed(offset).min(width - 1);
            sum = sum.wrapping_add(weight.wrapping_mul(i32::from(source_row[sx])));
        }
        round_div_clamp_u8::<DENOM, MUL, SHIFT>(sum)
    };
    for (x, target) in dst[..interior_start].iter_mut().enumerate() {
        *target = convolve_clamped(x);
    }
    if interior_start < interior_end {
        let interior_len = interior_end - interior_start;
        let taps: [&[u8]; TAPS] =
            std::array::from_fn(|index| &source_row[index..index + interior_len]);
        savgol_taps_slice::<RADIUS, TAPS, DENOM, MUL, SHIFT>(
            taps,
            weights,
            &mut dst[interior_start..interior_end],
        );
    }
    for (offset, target) in dst[right_start..].iter_mut().enumerate() {
        *target = convolve_clamped(right_start + offset);
    }
}

fn smooth_separable_savgol<
    const RADIUS: usize,
    const TAPS: usize,
    const DENOM: i32,
    const MUL: u32,
    const SHIFT: i32,
>(
    source: &GrayImage,
    weights: [i32; TAPS],
) -> GrayImage {
    debug_assert_eq!(TAPS, RADIUS * 2 + 1);
    let width = source.width();
    let height = source.height();
    let mut output = GrayImage::new(width, height, 255);
    // Stream horizontal + vertical passes in L2-resident 64-row bands, avoiding
    // a full-frame intermediate `GrayImage` allocation and 1-row Rayon tasks.
    const BAND_ROWS: usize = 64;
    output
        .data_mut()
        .par_chunks_mut(width * BAND_ROWS)
        .enumerate()
        .for_each_init(Vec::<u8>::new, |horiz_buf, (band_idx, band)| {
            let y0 = band_idx * BAND_ROWS;
            let band_h = band.len() / width;
            let y1 = y0 + band_h;
            let src_y0 = y0.saturating_sub(RADIUS);
            let src_y1 = (y1 + RADIUS).min(height);
            let needed_rows = src_y1 - src_y0;
            let needed_bytes = needed_rows * width;
            if horiz_buf.len() < needed_bytes {
                horiz_buf.resize(needed_bytes, 0);
            }
            for sy in src_y0..src_y1 {
                let row_idx = sy - src_y0;
                savgol_horizontal_row::<RADIUS, TAPS, DENOM, MUL, SHIFT>(
                    source.row(sy),
                    weights,
                    &mut horiz_buf[row_idx * width..(row_idx + 1) * width],
                );
            }
            for (dy, out_row) in band.chunks_exact_mut(width).enumerate() {
                let y = y0 + dy;
                let rows: [&[u8]; TAPS] = std::array::from_fn(|index| {
                    let offset = index as isize - RADIUS as isize;
                    let sy = y.saturating_add_signed(offset).min(height - 1);
                    let row_idx = sy - src_y0;
                    &horiz_buf[row_idx * width..(row_idx + 1) * width]
                });
                savgol_taps_slice::<RADIUS, TAPS, DENOM, MUL, SHIFT>(rows, weights, out_row);
            }
        });
    output
}

pub fn smooth_for_binarization(source: &GrayImage, dpi: f64) -> GrayImage {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return source.clone();
    }
    let radius = ((dpi / 150.0).round() as usize).clamp(1, 4);
    match radius {
        1 => source.clone(),
        2 => smooth_separable_savgol::<2, 5, SAVGOL_R2_DENOM, SAVGOL_R2_MUL, SAVGOL_R2_SHIFT>(
            source,
            SAVGOL_R2_WEIGHTS,
        ),
        3 => smooth_separable_savgol::<3, 7, SAVGOL_R3_DENOM, SAVGOL_R3_MUL, SAVGOL_R3_SHIFT>(
            source,
            SAVGOL_R3_WEIGHTS,
        ),
        4 => smooth_separable_savgol::<4, 9, SAVGOL_R4_DENOM, SAVGOL_R4_MUL, SAVGOL_R4_SHIFT>(
            source,
            SAVGOL_R4_WEIGHTS,
        ),
        _ => unreachable!("radius is clamped to 1..=4"),
    }
}

#[cfg(test)]
fn smoothing_coefficients(radius: usize, degree: usize) -> Vec<f64> {
    let terms = degree + 1;
    let stride = terms + 1;
    let mut normal = vec![0.0; terms * stride];
    for offset in -(radius as isize)..=radius as isize {
        let x = offset as f64;
        let powers: Vec<f64> = (0..terms).map(|power| x.powi(power as i32)).collect();
        for row in 0..terms {
            let start = row * stride;
            for (accumulated, factor) in normal[start..start + terms].iter_mut().zip(&powers) {
                *accumulated += powers[row] * factor;
            }
            normal[start + terms] += f64::from(row == 0);
        }
    }
    let polynomial =
        solve(normal, terms).unwrap_or_else(|| vec![1.0 / (radius * 2 + 1) as f64; terms]);
    (-(radius as isize)..=radius as isize)
        .map(|offset| {
            polynomial
                .iter()
                .enumerate()
                .map(|(power, coefficient)| coefficient * (offset as f64).powi(power as i32))
                .sum()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aud6_paper_calibration_respects_cluster_sample_count_and_extent() {
        let mut split = GrayImage::new(12, 12, 90);
        for y in 6..12 {
            split.row_mut(y).fill(210);
        }
        let unchanged = split.clone();
        calibrate_paper_field(&mut split, None, None, None);
        assert_eq!(split, unchanged);

        for stripe_width in [8, 9] {
            let mut image = GrayImage::new(24, 16, 200);
            for y in 0..16 {
                for x in stripe_width..24 {
                    image.set(x, y, (25 + (x * 7 + y * 13) % 100) as u8);
                }
            }
            let before = image.clone();
            calibrate_paper_field(&mut image, None, None, None);
            if stripe_width == 8 {
                // The cluster spans seven intervals, less than a third of 24.
                assert_eq!(image, before);
            } else {
                assert_eq!(image.get(8, 15), 255);
                assert_eq!(image.get(13, 0), 148);
            }
        }
    }

    #[test]
    fn aud6_paper_calibration_neutralizes_stock_and_keeps_unrelated_ink_colors() {
        let mut luminance = GrayImage::new(24, 16, 200);
        let mut rgb = RgbImage::new(24, 16, [220, 200, 160]);
        let mut protected = BinaryImage::new(12, 8);
        protected.set(3, 2, true);
        for y in 4..6 {
            for x in 6..8 {
                luminance.set(x, y, 180);
                rgb.set(x, y, [30, 90, 160]);
            }
        }
        for y in 9..12 {
            for x in 4..12 {
                luminance.set(x, y, 180);
                rgb.set(x, y, [198, 180, 144]);
            }
        }
        rgb.set(2, 2, [80, 80, 80]);

        calibrate_paper_field(&mut luminance, Some(&mut rgb), None, Some(&protected));

        assert_eq!(rgb.get(23, 15), [255, 255, 255]);
        assert_eq!(rgb.get(4, 9), [230, 230, 230]);
        assert_eq!(rgb.get(6, 4), [30, 90, 160]);
        assert_eq!(rgb.get(2, 2), [93, 102, 128]);
        assert_eq!(luminance.get(23, 15), 255);
        assert_eq!(luminance.get(4, 9), 254);
        assert_eq!(luminance.get(6, 4), 230);
    }

    #[test]
    fn aud6_paper_plausibility_requires_minimum_luminance_coverage_and_agreement() {
        for (background, sample, count, expected) in [
            (146, 128, 18, true),
            (146, 128, 17, false),
            (147, 128, 18, false),
            (128, 128, 18, true),
            (128, 127, 18, false),
            (127, 230, 18, false),
        ] {
            // Dark stock with a few light marks must not look like paper unless
            // those marks meet the 18% coverage and 18-level agreement bounds.
            let mut source = GrayImage::new(10, 10, 24);
            source.data_mut()[..count].fill(sample);
            let mut coefficients = vec![0.0; SURFACE_TERMS];
            coefficients[0] = f64::from(background);
            let models = [
                BackgroundModel::Surface(coefficients),
                BackgroundModel::Reconstruction {
                    image: GrayImage::new(8, 8, background - 6),
                    floor: f64::from(background),
                },
            ];
            for model in models {
                assert_eq!(
                    paper_background_plausible(&source, &model),
                    expected,
                    "background={background}, sample={sample}, coverage={count}%"
                );
            }
        }
    }

    #[test]
    fn aud6_surface_validation_admits_boundaries_and_rejects_invalid_fits() {
        let boundary = SurfaceDiagnostics {
            accepted_samples: 80,
            median_absolute_residual: 4.0,
            p90_absolute_residual: 32.0,
            minimum: 65.0,
            maximum: 320.0,
        };
        assert!(validate_surface(boundary));
        assert!(validate_surface(SurfaceDiagnostics {
            minimum: 1.0,
            maximum: 256.0,
            ..boundary
        }));
        for invalid in [
            SurfaceDiagnostics {
                accepted_samples: 79,
                ..boundary
            },
            SurfaceDiagnostics {
                median_absolute_residual: f64::NAN,
                ..boundary
            },
            SurfaceDiagnostics {
                p90_absolute_residual: 32.01,
                ..boundary
            },
            SurfaceDiagnostics {
                p90_absolute_residual: f64::NEG_INFINITY,
                ..boundary
            },
            SurfaceDiagnostics {
                minimum: 0.99,
                maximum: 255.0,
                ..boundary
            },
            SurfaceDiagnostics {
                minimum: 66.0,
                maximum: 320.01,
                ..boundary
            },
            SurfaceDiagnostics {
                minimum: 64.99,
                ..boundary
            },
        ] {
            assert!(!validate_surface(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn aud6_paper_model_flattens_curved_stock_around_a_masked_ink_line() {
        let (width, height) = (18, 15);
        let mut candidate = GrayImage::new(width, height, 0);
        for y in 0..height {
            for x in 0..width {
                let stock = 168 + 3 * x + y.abs_diff(7).pow(2) / 4 + x * y / 24;
                candidate.set(x, y, stock as u8);
            }
        }
        let mut source = candidate.clone();
        let mut mask = BinaryImage::new(width, height);
        for x in 4..14 {
            source.set(x, 7, 32);
            mask.set(x, 7, true);
        }
        let preparation = IlluminationPreparation {
            small: source.clone(),
            candidate,
            surface_basis: SurfaceBasis::new(width, height),
        };
        let model = paper_background_model(preparation, Some(&mask));
        let normalized = normalize_with_model(&source, &model);
        for y in 0..height {
            for x in 0..width {
                let sample = normalized.get(x, y);
                if mask.get(x, y) {
                    assert!((34..=50).contains(&sample), "ink at ({x}, {y}) is {sample}");
                } else {
                    assert!(sample >= 250, "paper at ({x}, {y}) is {sample}");
                }
            }
        }
    }

    #[test]
    fn aud6_reusable_model_matches_full_page_at_offset_crop_coordinates() {
        let mut coefficients = vec![0.0; SURFACE_TERMS];
        coefficients[0] = 160.0;
        coefficients[1] = 40.0;
        coefficients[X_TERMS] = 20.0;
        coefficients[X_TERMS + 1] = 16.0;
        let mut field = GrayImage::new(8, 8, 0);
        for y in 0..8 {
            for x in 0..8 {
                field.set(x, y, (84 + 10 * x + 6 * y + x * y) as u8);
            }
        }
        let mut page_gray = GrayImage::new(9, 9, 51);
        let mut page_rgb = RgbImage::new(9, 9, [100, 60, 13]);
        let mut crop_gray = GrayImage::new(8, 8, 51);
        let mut crop_rgb = RgbImage::new(8, 8, [100, 60, 13]);
        // A bright, tinted mark can exceed the modeled paper luminance, and a
        // zero-luminance pixel still scales by the background factor on full pages.
        page_gray.set(8, 4, 229);
        page_rgb.set(8, 4, [250, 230, 170]);
        crop_gray.set(7, 3, 229);
        crop_rgb.set(7, 3, [250, 230, 170]);
        page_gray.set(2, 6, 0);
        page_rgb.set(2, 6, [0, 0, 10]);
        crop_gray.set(1, 5, 0);
        crop_rgb.set(1, 5, [0, 0, 10]);
        let page_coordinate = |x, y| ((x + 1) as f64 / 8.0, (y + 1) as f64 / 8.0);
        for (background, midpoint_gray, midpoint_rgb) in [
            (BackgroundModel::Surface(coefficients), 81, [159, 96, 21]),
            (
                BackgroundModel::Reconstruction {
                    image: field,
                    floor: 122.0,
                },
                85,
                [167, 100, 22],
            ),
        ] {
            let gray_page = normalize_with_model(&page_gray, &background);
            let rgb_page = normalize_rgb_with_model(&page_rgb, &background);
            let model = ReusableIlluminationModel {
                background,
                color_policy: ReusableColorPolicy::Background,
            };
            let gray = normalize_region_with_reusable_model(&crop_gray, &model, page_coordinate);
            let rgb = normalize_rgb_region_with_reusable_model(
                &crop_gray,
                &crop_rgb,
                &model,
                page_coordinate,
            );
            assert_eq!(gray.get(3, 3), midpoint_gray);
            assert_eq!(rgb.get(3, 3), midpoint_rgb);
            for y in 0..8 {
                for x in 0..8 {
                    assert_eq!(
                        gray.get(x, y),
                        gray_page.get(x + 1, y + 1),
                        "gray ({x}, {y})"
                    );
                    assert_eq!(rgb.get(x, y), rgb_page.get(x + 1, y + 1), "RGB ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn aud6_photo_preservation_blends_at_bilinear_alpha_and_keeps_endpoints() {
        let gray = GrayImage::new(9, 9, 160);
        let rgb = RgbImage::new(9, 9, [180, 160, 120]);
        let mut alpha = GrayImage::new(8, 8, 0);
        alpha.set(4, 3, 64);
        alpha.set(3, 4, 128);
        alpha.set(4, 4, 192);
        alpha.set(7, 7, 255);
        let (gray, rgb) =
            normalize_illumination_pair_with_masks(&gray, &rgb, None, None, Some(&alpha));
        // The center lies halfway between four alpha samples averaging 96.
        assert_eq!(gray.get(4, 4), 219);
        assert_eq!(rgb.get(4, 4), [227, 219, 204]);
        assert_eq!(gray.get(0, 0), 255);
        assert_eq!(rgb.get(0, 0), [255; 3]);
        assert_eq!(gray.get(8, 8), 160);
        assert_eq!(rgb.get(8, 8), [180, 160, 120]);
    }

    #[test]
    fn aud6_conservative_levels_use_robust_endpoints_and_limit_shared_rgb_gain() {
        let mut gray = GrayImage::with_stride(10, 10, 14, 255);
        for y in 0..10 {
            gray.row_mut(y).fill(if y < 5 { 60 } else { 160 });
        }
        gray.set(0, 0, 0);
        gray.set(9, 9, 255);
        gray.set(5, 2, 110);
        let mut rgb = RgbImage::new(10, 10, [100, 70, 10]);
        rgb.set(5, 2, [100, 80, 20]);
        rgb.set(7, 8, [250, 100, 40]);
        assert_eq!(robust_image_percentile(&gray, 0.02), 60.0);
        assert_eq!(robust_image_percentile(&gray, 0.98), 160.0);
        let normalized = conservative_luminance_levels(&gray, &rgb);
        assert_eq!(normalized.get(0, 0), [100, 70, 10]);
        assert_eq!(normalized.get(1, 0), [84, 59, 8]);
        assert_eq!(normalized.get(5, 2), [103, 83, 21]);
        assert_eq!(normalized.get(7, 8), [255, 102, 41]);
        let conservative_model = ReusableIlluminationModel {
            background: BackgroundModel::Surface(vec![0.0; SURFACE_TERMS]),
            color_policy: ReusableColorPolicy::Conservative {
                low: 60.0,
                high: 160.0,
            },
        };
        assert_eq!(
            normalize_rgb_region_with_reusable_model(&gray, &rgb, &conservative_model, |_, _| (
                0.0, 0.0
            )),
            normalized
        );
        let unchanged_model = ReusableIlluminationModel {
            background: BackgroundModel::Surface(vec![0.0; SURFACE_TERMS]),
            color_policy: ReusableColorPolicy::Unchanged,
        };
        assert_eq!(
            normalize_rgb_region_with_reusable_model(&gray, &rgb, &unchanged_model, |_, _| (
                0.0, 0.0
            )),
            rgb
        );
    }

    #[test]
    fn aud6_mask_refinement_removes_dark_outliers_and_undersampled_lines() {
        for columns in [false, true] {
            let (width, height) = if columns { (8, 12) } else { (12, 8) };
            let index = |line, position| {
                if columns {
                    position * width + line
                } else {
                    line * width + position
                }
            };
            let mut source = GrayImage::new(width, height, 200);
            source.data_mut()[index(5, 7)] = 65;
            let mut mask = vec![true; width * height];
            for position in 2..12 {
                mask[index(2, position)] = false;
            }
            let mut expected = mask.clone();
            expected[index(2, 0)] = false;
            expected[index(2, 1)] = false;
            expected[index(5, 7)] = false;
            refine_line_mask(&source, &mut mask, columns, 3);
            assert_eq!(mask, expected, "columns={columns}");
        }
    }

    #[test]
    fn aud6_mask_erosion_excludes_frame_and_all_eight_neighbors_of_a_hole() {
        let (width, height) = (9, 8);
        let mut mask = vec![true; width * height];
        mask[4 * width + 3] = false;
        let eroded = erode_mask_3x3(&mask, width, height);
        for (index, kept) in eroded.into_iter().enumerate() {
            let (x, y) = (index % width, index / width);
            let off_frame = (1..8).contains(&x) && (1..7).contains(&y);
            let off_hole = !(2..=4).contains(&x) || !(3..=5).contains(&y);
            assert_eq!(kept, off_frame && off_hole, "({x}, {y})");
        }
    }

    #[test]
    fn aud6_weighted_surface_equations_use_only_selected_samples_and_are_symmetric() {
        let mut target = GrayImage::new(33, 33, 199);
        let mut mask = vec![false; 33 * 33];
        let mut weights = vec![1.0; mask.len()];
        for (x, y, value, weight) in [(0, 0, 20, 5.0), (16, 16, 100, 0.5), (32, 32, 160, 2.5)] {
            target.set(x, y, value);
            mask[y * 33 + x] = true;
            weights[y * 33 + x] = weight;
        }
        let system =
            accumulate_surface_system(&target, &mask, &weights, &SurfaceBasis::new(33, 33));
        let entry = |row, col| system[row * SURFACE_STRIDE + col];
        // The corner, center and opposite corner have coordinates -1, 0, 1
        // on both axes and effective weights 2, 1/2, 1 after edge weighting.
        assert_eq!(entry(0, 0), 3.5);
        assert_eq!(entry(0, 1), -1.0);
        assert_eq!(entry(1, X_TERMS), 3.0);
        assert_eq!(entry(0, 2), 2.5);
        assert_eq!(entry(0, SURFACE_TERMS), 250.0);
        assert_eq!(entry(1, SURFACE_TERMS), 120.0);
        assert_eq!(entry(2, SURFACE_TERMS), 150.0);
        for row in 0..SURFACE_TERMS {
            for col in 0..row {
                assert_eq!(entry(row, col), entry(col, row), "({row}, {col})");
            }
        }
    }

    #[test]
    fn aud6_regularized_solver_recovers_a_known_coupled_solution() {
        let mut system = vec![0.0; SURFACE_SYSTEM_LEN];
        assert!(cholesky_solve_regularized(system.clone()).is_none());
        for i in 0..SURFACE_TERMS {
            system[i * SURFACE_STRIDE + i] = 4.0;
        }
        system[1] = 1.0;
        system[SURFACE_STRIDE] = 1.0;
        // The regularized diagonal is 4.0004, with A[0, 1] = A[1, 0] = 1.
        system[SURFACE_TERMS] = 5.0008;
        system[SURFACE_STRIDE + SURFACE_TERMS] = -10.0012;
        system[SURFACE_SYSTEM_LEN - 1] = 4.0004;
        let solution = cholesky_solve_regularized(system).expect("positive definite system");
        let mut expected = vec![0.0; SURFACE_TERMS];
        expected[0] = 2.0;
        expected[1] = -3.0;
        expected[SURFACE_TERMS - 1] = 1.0;
        for (actual, expected) in solution.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
        }
    }

    #[test]
    fn aud6_masked_residual_averages_absolute_errors_at_selected_pixels() {
        let mut source = GrayImage::new(8, 8, 0);
        source.set(2, 1, 100);
        source.set(6, 4, 170);
        let mut reconstruction = GrayImage::new(8, 8, 255);
        reconstruction.set(2, 1, 90);
        reconstruction.set(6, 4, 190);
        let mut mask = vec![false; 64];
        mask[10] = true;
        mask[38] = true;
        let basis = SurfaceBasis::new(8, 8);
        let mut coefficients = vec![0.0; SURFACE_TERMS];
        coefficients[0] = 140.0;
        assert_eq!(
            masked_model_residual(&source, &mask, &basis, Some(&coefficients), None),
            35.0
        );
        assert_eq!(
            masked_model_residual(&source, &mask, &basis, None, Some(&reconstruction)),
            15.0
        );
    }

    #[test]
    fn aud6_percentile_interpolates_and_smoothing_reproduces_a_quadratic() {
        let mut samples = [20.0, 7.0, 1.0, 11.0, 41.0, 3.0];
        assert_eq!(percentile(&mut samples, 0.0), 1.0);
        assert_eq!(percentile(&mut samples, 0.3), 5.0);
        assert_eq!(percentile(&mut samples, 0.5), 9.0);
        assert_eq!(percentile(&mut samples, 1.0), 41.0);

        let coefficients = smoothing_coefficients(2, 2);
        assert_eq!(coefficients.len(), 5);
        let weight_sum: f64 = coefficients.iter().sum();
        for (actual, numerator) in coefficients.into_iter().zip([-3.0, 12.0, 17.0, 12.0, -3.0]) {
            assert!((actual / weight_sum - numerator / 35.0).abs() < 1e-12);
        }
    }

    #[test]
    fn normalization_flattens_a_gradient_without_erasing_ink() {
        let mut image = GrayImage::new(120, 80, 255);
        for y in 0..80 {
            for x in 0..120 {
                let background = 170 + x * 70 / 119;
                image.set(x, y, background as u8);
            }
        }
        for y in 30..35 {
            for x in 20..100 {
                image.set(x, y, 30);
            }
        }
        let normalized = normalize_illumination(&image, 300.0);
        assert!(
            i16::from(normalized.get(10, 10)).abs_diff(i16::from(normalized.get(110, 10))) < 20
        );
        assert!(normalized.get(50, 32) < 80);
    }

    #[test]
    fn masked_semantic_gradient_uses_robust_multiplicative_white_balance() {
        let mut source = GrayImage::new(240, 180, 210);
        for y in 0..source.height() {
            for x in 0..source.width() {
                source.set(x, y, (196 + 18 * x / 239 + 8 * y / 179) as u8);
            }
        }
        let mut semantic_mask = BinaryImage::new(source.width(), source.height());
        let mut semantic_alpha = GrayImage::new(source.width(), source.height(), 0);
        let center_x = 120.0;
        let center_y = 90.0;
        for y in 28..152 {
            for x in 48..192 {
                semantic_mask.set(x, y, true);
                semantic_alpha.set(x, y, 255);
                let radius =
                    (((x as f64 - center_x).powi(2) + (y as f64 - center_y).powi(2)).sqrt() / 82.0)
                        .clamp(0.0, 1.0);
                source.set(x, y, (42.0 + 164.0 * radius).round() as u8);
            }
        }

        let normalized = normalize_illumination_with_masks(
            &source,
            300.0,
            Some(&semantic_mask),
            Some(&semantic_alpha),
            None,
        );

        assert!(normalized.get(12, 12) >= 245);
        assert!(normalized.get(120, 90) < 80);
        let middle = normalized.get(160, 90);
        assert!(
            (110..=190).contains(&middle),
            "semantic middle tone was flattened: {middle}"
        );
    }

    #[test]
    fn surface_fit_reports_bounded_residuals_and_sparse_input_uses_fallback() {
        let mut source = GrayImage::new(120, 80, 230);
        let mut candidate = GrayImage::new(120, 80, 230);
        for y in 0..80 {
            for x in 0..120 {
                let value = 175 + (55 * x / 119) + (8 * y / 79);
                source.set(x, y, value as u8);
                candidate.set(x, y, value as u8);
            }
        }
        let fit = fit_masked_surface_for_test(&source, &candidate, None)
            .expect("smooth surface must fit");
        let surface_basis = SurfaceBasis::new(source.width(), source.height());
        let mut residuals =
            surface_residuals(&candidate, &fit.mask, &surface_basis, &fit.coefficients);
        assert_eq!(fit.mask.iter().filter(|&&kept| kept).count(), 118 * 78);
        assert!(percentile(&mut residuals, 0.5) < 0.75);
        assert!(percentile(&mut residuals, 0.9) < 1.5);

        let sparse = GrayImage::new(8, 8, 220);
        assert!(fit_masked_surface_for_test(&sparse, &sparse, None).is_none());
        let normalized = normalize_illumination(&sparse, 300.0);
        assert!(normalized.data().iter().all(|value| *value >= 230));
    }

    #[test]
    fn ridge_keeps_a_quadrant_only_surface_system_bounded() {
        let mut source = GrayImage::new(120, 80, 0);
        let candidate = GrayImage::new(120, 80, 220);
        for y in 0..40 {
            for x in 0..60 {
                source.set(x, y, 220);
            }
        }
        let surface_basis = SurfaceBasis::new(source.width(), source.height());
        let mask = refined_surface_mask(&source, &candidate, None);
        let accepted = mask.iter().filter(|&&included| included).count();
        let system =
            accumulate_surface_system(&candidate, &mask, &vec![1.0; mask.len()], &surface_basis);
        let coefficients = cholesky_solve_regularized(system)
            .expect("ridge must solve a quadrant-only sample distribution");
        let (minimum, maximum) = surface_range(&surface_basis, &coefficients);

        assert!(accepted >= SURFACE_TERMS * 2);
        assert!(minimum.is_finite() && maximum.is_finite());
        assert!(minimum >= -64.0, "minimum={minimum}");
        assert!(maximum <= 320.0, "maximum={maximum}");
    }

    #[test]
    fn paper_surface_excludes_a_dark_picture_and_avoids_a_bright_boundary_ring() {
        let mut source = GrayImage::new(240, 180, 230);
        for y in 0..source.height() {
            for x in 0..source.width() {
                source.set(x, y, (214 + x * 16 / (source.width() - 1)) as u8);
            }
        }
        let mut picture_mask = BinaryImage::new(source.width(), source.height());
        for y in 42..138 {
            for x in 66..174 {
                picture_mask.set(x, y, true);
                source.set(
                    x,
                    y,
                    if y < 90 {
                        36 + ((x * 13 + y * 7) % 28) as u8
                    } else {
                        190 + ((x * 5 + y * 3) % 20) as u8
                    },
                );
            }
        }

        let normalized =
            normalize_illumination_with_masks(&source, 300.0, Some(&picture_mask), None, None);
        let paper_reference = normalized.get(40, 90);
        let left_boundary = normalized.get(65, 90);
        let right_boundary = normalized.get(174, 90);
        let light_picture = normalized.get(120, 110);

        assert!(
            paper_reference >= 250
                && left_boundary.abs_diff(paper_reference) <= 4
                && right_boundary.abs_diff(paper_reference) <= 4,
            "picture boundary changed the paper endpoint: reference={paper_reference}, left={left_boundary}, right={right_boundary}"
        );
        assert!(
            normalized.get(120, 60) < 120,
            "dark picture tone was brightened by the paper surface: {}",
            normalized.get(120, 60)
        );
        assert!(
            light_picture <= 250,
            "the paper fit brightened a light picture tone to white: {light_picture}"
        );
    }

    #[test]
    fn quality_model_never_applies_content_shaped_reconstruction() {
        let mut source = GrayImage::new(180, 120, 230);
        for y in 25..95 {
            for x in 65..145 {
                let edge_distance = (x - 65).min(144 - x).min((y - 25).min(94 - y));
                let shadow = (edge_distance.min(18) * 24 / 18) as u8;
                source.set(x, y, 230 - shadow);
            }
        }
        let (small, candidate) = reconstructed_background_for_test(&source);
        let surface_basis = SurfaceBasis::new(small.width(), small.height());
        let fit = fit_masked_surface_with_basis(&small, &candidate, None, &surface_basis)
            .expect("the local-shadow fixture must retain enough surface samples");
        let model = select_background_model(&small, candidate, &surface_basis, fit, false);
        assert!(matches!(model, BackgroundModel::Surface(_)));
    }

    #[test]
    fn paper_shoulder_removes_low_contrast_show_through_but_keeps_sharp_faint_ink() {
        // The background model normally maps the dominant paper cluster to
        // 255 before this calibration runs. Keep that realistic endpoint here
        // so the test catches an accidental early return before the shoulder.
        let mut normalized = GrayImage::new(240, 180, 255);
        for y in 40..72 {
            for x in 36..92 {
                normalized.set(x, y, 226);
            }
        }
        for y in 104..116 {
            for x in 52..188 {
                normalized.set(x, y, 174);
            }
        }

        calibrate_paper_field(&mut normalized, None, None, None);

        assert!(normalized.get(64, 56) >= 248);
        assert!(normalized.get(120, 110) <= 190);
        assert_eq!(normalized.get(12, 12), 255);
    }

    #[test]
    fn paper_shoulder_keeps_sparse_low_contrast_marks_on_the_base_curve() {
        let mut normalized = GrayImage::new(240, 180, 255);
        for y in 60..72 {
            for x in 80..112 {
                normalized.set(x, y, 220);
            }
        }

        calibrate_paper_field(&mut normalized, None, None, None);

        assert_eq!(normalized.get(90, 66), 220);
        assert_eq!(normalized.get(12, 12), 255);
    }

    #[test]
    fn paper_shoulder_does_not_lift_protected_faint_text() {
        let mut normalized = GrayImage::new(240, 180, 255);
        let mut protected = BinaryImage::new(240, 180);
        for y in 36..104 {
            for x in 28..118 {
                normalized.set(x, y, 220);
            }
        }
        for y in 120..132 {
            for x in 64..176 {
                normalized.set(x, y, 220);
                protected.set(x, y, true);
            }
        }

        calibrate_paper_field(&mut normalized, None, None, Some(&protected));

        assert!(normalized.get(72, 64) >= 246);
        assert_eq!(normalized.get(100, 126), 220);
    }

    #[test]
    fn full_bleed_color_uses_ratio_preserving_conservative_levels() {
        let mut rgb = RgbImage::new(240, 180, [72, 19, 16]);
        for y in 0..rgb.height() {
            for x in 0..rgb.width() {
                let texture = ((x * 17 + y * 11 + x * y % 31) % 35) as u8;
                rgb.set(
                    x,
                    y,
                    [
                        62_u8.saturating_add(texture),
                        15_u8.saturating_add(texture / 4),
                        13_u8.saturating_add(texture / 5),
                    ],
                );
            }
        }
        for y in 35..65 {
            for x in 40..200 {
                rgb.set(x, y, [175, 145, 78]);
            }
        }
        let mut luminance = GrayImage::new(rgb.width(), rgb.height(), 0);
        for y in 0..rgb.height() {
            for x in 0..rgb.width() {
                let pixel = rgb.get(x, y);
                luminance.set(
                    x,
                    y,
                    ((u32::from(pixel[0]) * 77
                        + u32::from(pixel[1]) * 150
                        + u32::from(pixel[2]) * 29
                        + 128)
                        >> 8) as u8,
                );
            }
        }

        let model = background_model(&luminance, None);
        assert!(!paper_background_plausible(&luminance, &model));
        let normalized = normalize_illumination_rgb(&luminance, &rgb, 300.0);
        let mut maximum_ratio_error = 0.0_f64;
        let mut source_luminance_sum = 0_u64;
        let mut output_luminance_sum = 0_u64;
        for y in 0..rgb.height() {
            for x in 0..rgb.width() {
                let before = rgb.get(x, y);
                let after = normalized.get(x, y);
                source_luminance_sum += u64::from(luminance.get(x, y));
                output_luminance_sum += u64::from(
                    ((u32::from(after[0]) * 77
                        + u32::from(after[1]) * 150
                        + u32::from(after[2]) * 29
                        + 128)
                        >> 8) as u8,
                );
                for channel in 1..3 {
                    let before_ratio = f64::from(before[channel]) / f64::from(before[0]).max(1.0);
                    let after_ratio = f64::from(after[channel]) / f64::from(after[0]).max(1.0);
                    maximum_ratio_error =
                        maximum_ratio_error.max((before_ratio - after_ratio).abs());
                }
            }
        }
        assert!(
            maximum_ratio_error < 0.025,
            "channel ratio changed by {maximum_ratio_error}"
        );
        assert!(
            output_luminance_sum < source_luminance_sum * 13 / 10,
            "full-bleed fixture was washed out"
        );
        assert!(
            normalized.get(10, 10)[0] < 130,
            "full-bleed dark color was mistaken for paper: {:?}",
            normalized.get(10, 10)
        );
        let reusable = reusable_illumination_model(&luminance);
        let detail =
            normalize_rgb_region_with_reusable_model(&luminance, &rgb, &reusable, |x, y| {
                (
                    normalized_coordinate(x, rgb.width()),
                    normalized_coordinate(y, rgb.height()),
                )
            });
        assert!(
            detail.get(10, 10)[0] < 130,
            "detail renderer mistook full-bleed dark color for paper: {:?}",
            detail.get(10, 10)
        );
        let (_, paired) =
            normalize_illumination_pair_with_masks(&luminance, &rgb, None, None, None);
        assert!(
            paired.get(10, 10)[0] < 130,
            "paired renderer mistook full-bleed dark color for paper: {:?}",
            paired.get(10, 10)
        );
    }

    #[test]
    fn savgol_is_an_explicit_bw_only_step() {
        let mut source = GrayImage::new(31, 31, 220);
        for y in 8..23 {
            source.set(15, y, if y % 2 == 0 { 15 } else { 75 });
        }
        let normalized = normalize_illumination(&source, 300.0);
        let threshold_input = smooth_for_binarization(&normalized, 300.0);
        assert_ne!(normalized, threshold_input);
        assert!(normalized.get(15, 14).abs_diff(normalized.get(15, 15)) > 20);
    }

    fn reference_surface(
        coefficients: &[f64],
        x_terms: usize,
        y_terms: usize,
        x: f64,
        y: f64,
    ) -> f64 {
        assert_eq!((x_terms, y_terms), (8, 5));
        let tx = chebyshev_basis::<8>(x);
        let ty = chebyshev_basis::<5>(y);
        let mut index = 0;
        let mut sum = 0.0;
        for y_value in ty {
            for &x_value in &tx {
                sum += coefficients[index] * x_value * y_value;
                index += 1;
            }
        }
        sum
    }

    #[test]
    fn separable_chebyshev_evaluation_matches_reference_tensor_basis() {
        let coefficients = (0..40)
            .map(|index| ((index * 37 % 19) as f64 - 9.0) / 7.0)
            .collect::<Vec<_>>();
        let x_basis = precompute_chebyshev::<8>(113);
        let y_basis = precompute_chebyshev::<5>(79);
        for (y, y_values) in y_basis.iter().enumerate() {
            let mut row_coefficients = [0.0; 8];
            for y_term in 0..5 {
                for x_term in 0..8 {
                    row_coefficients[x_term] +=
                        coefficients[y_term * 8 + x_term] * y_values[y_term];
                }
            }
            for (x, x_values) in x_basis.iter().enumerate() {
                let actual = row_coefficients
                    .iter()
                    .zip(x_values)
                    .map(|(coefficient, basis)| coefficient * basis)
                    .sum::<f64>();
                let expected = reference_surface(
                    &coefficients,
                    8,
                    5,
                    normalized_coordinate(x, 113),
                    normalized_coordinate(y, 79),
                );
                assert!((actual - expected).abs() <= 1e-12);
            }
        }
    }

    #[test]
    fn smooth_for_binarization_is_bit_identical_to_per_pixel_convolve() {
        fn ref_convolve(
            source: &GrayImage,
            x: usize,
            y: usize,
            horizontal: bool,
            coefficients: &[f64],
            radius: usize,
        ) -> u8 {
            let mut sum = 0.0;
            let mut weight = 0.0;
            for (index, &c) in coefficients.iter().enumerate() {
                let offset = index as isize - radius as isize;
                let sx = if horizontal {
                    x.saturating_add_signed(offset).min(source.width() - 1)
                } else {
                    x
                };
                let sy = if horizontal {
                    y
                } else {
                    y.saturating_add_signed(offset).min(source.height() - 1)
                };
                sum += c * f64::from(source.get(sx, sy));
                weight += c;
            }
            (sum / weight.max(1e-9)).round().clamp(0.0, 255.0) as u8
        }

        let mut state = 0x534d_4f4f_5448_5f52_u64;
        for (width, height, stride_pad) in [
            (0, 0, 0),
            (1, 1, 3),
            (2, 3, 1),
            (4, 4, 3),
            (5, 7, 3),
            (67, 53, 3),
        ] {
            let mut random = GrayImage::with_stride(width, height, width + stride_pad, 0);
            let mut extremes = GrayImage::new(width, height, 0);
            for y in 0..height {
                for x in 0..width {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    random.set(x, y, (state >> 56) as u8);
                    // Checkerboard of 0/255 drives both negative undershoot and >255 overshoot.
                    extremes.set(x, y, if (x + y) % 2 == 0 { 0 } else { 255 });
                }
            }
            for (kind, src) in [("random", &random), ("extremes", &extremes)] {
                for dpi in [150.0f64, 300.0, 450.0, 600.0] {
                    if width == 0 || height == 0 {
                        assert_eq!(smooth_for_binarization(src, dpi), src.clone());
                        continue;
                    }
                    let radius = ((dpi / 150.0).round() as usize).clamp(1, 4);
                    if radius == 1 {
                        assert_eq!(
                            smooth_for_binarization(src, dpi),
                            *src,
                            "{kind} {width}x{height} radius=1 dpi={dpi}"
                        );
                        continue;
                    }
                    let coeffs = smoothing_coefficients(radius, 2);
                    let mut h = GrayImage::new(width, height, 255);
                    for y in 0..height {
                        for x in 0..width {
                            h.set(x, y, ref_convolve(src, x, y, true, &coeffs, radius));
                        }
                    }
                    let mut expected = GrayImage::new(width, height, 255);
                    for y in 0..height {
                        for x in 0..width {
                            expected.set(x, y, ref_convolve(&h, x, y, false, &coeffs, radius));
                        }
                    }
                    assert_eq!(
                        smooth_for_binarization(src, dpi),
                        expected,
                        "{kind} {width}x{height} radius={radius} dpi={dpi}"
                    );
                }
            }
        }
    }

    #[test]
    fn background_simd_kernels_match_exact_scalar_reference() {
        assert_eq!(verify_simd_oracle(), Ok(()));
    }

    #[test]
    fn blend_preserved_luminance_and_color_are_bit_exact_to_reference() {
        fn ref_blend_gray(source: &GrayImage, normalized: &mut GrayImage, alpha: &GrayImage) {
            let width = normalized.width();
            let height = normalized.height();
            for y in 0..height {
                for x in 0..width {
                    let sx = source_coordinate(x, width, alpha.width());
                    let sy = source_coordinate(y, height, alpha.height());
                    let weight = sample_bilinear(alpha, sx, sy) / 255.0;
                    let value = (f64::from(normalized.get(x, y)) * (1.0 - weight)
                        + f64::from(source.get(x, y)) * weight)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    normalized.set(x, y, value);
                }
            }
        }

        fn ref_blend_rgb(source: &RgbImage, normalized: &mut RgbImage, alpha: &GrayImage) {
            let width = normalized.width();
            let height = normalized.height();
            for y in 0..height {
                for x in 0..width {
                    let sx = source_coordinate(x, width, alpha.width());
                    let sy = source_coordinate(y, height, alpha.height());
                    let weight = sample_bilinear(alpha, sx, sy) / 255.0;
                    let src = source.get(x, y);
                    let dst = normalized.get(x, y);
                    let out = [
                        (f64::from(dst[0]) * (1.0 - weight) + f64::from(src[0]) * weight)
                            .round()
                            .clamp(0.0, 255.0) as u8,
                        (f64::from(dst[1]) * (1.0 - weight) + f64::from(src[1]) * weight)
                            .round()
                            .clamp(0.0, 255.0) as u8,
                        (f64::from(dst[2]) * (1.0 - weight) + f64::from(src[2]) * weight)
                            .round()
                            .clamp(0.0, 255.0) as u8,
                    ];
                    normalized.set(x, y, out);
                }
            }
        }

        let mut state = 0x14a0_b1e4_d987_6543_u64;
        let mut next_u8 = || -> u8 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        };

        for ((width, height), (alpha_w, alpha_h)) in [
            ((1, 1), (1, 1)),
            ((23, 19), (23, 19)),
            ((67, 53), (17, 13)),
            ((19, 17), (31, 29)),
        ] {
            let mut src_gray = GrayImage::with_stride(width, height, width + 3, 0);
            let mut base_gray = GrayImage::new(width, height, 0);
            let mut src_rgb = RgbImage::new(width, height, [0; 3]);
            let mut base_rgb = RgbImage::new(width, height, [0; 3]);
            for y in 0..height {
                for x in 0..width {
                    src_gray.set(x, y, next_u8());
                    base_gray.set(x, y, next_u8());
                    src_rgb.set(x, y, [next_u8(), next_u8(), next_u8()]);
                    base_rgb.set(x, y, [next_u8(), next_u8(), next_u8()]);
                }
            }

            let all_zero_alpha = GrayImage::with_stride(alpha_w, alpha_h, alpha_w + 2, 0);
            let mut sparse_alpha = GrayImage::with_stride(alpha_w, alpha_h, alpha_w + 2, 0);
            for y in (alpha_h / 4)..(alpha_h * 3 / 4).max(1) {
                for x in (alpha_w / 3)..(alpha_w * 2 / 3).max(1) {
                    sparse_alpha.set(x, y, next_u8());
                }
            }
            let mut full_alpha = GrayImage::new(alpha_w, alpha_h, 255);
            if alpha_w > 1 && alpha_h > 1 {
                full_alpha.set(0, 0, 0);
                full_alpha.set(alpha_w - 1, alpha_h - 1, 127);
            }

            for (label, alpha) in [
                ("all_zero", &all_zero_alpha),
                ("sparse", &sparse_alpha),
                ("full", &full_alpha),
            ] {
                let mut actual_gray = base_gray.clone();
                let mut expected_gray = base_gray.clone();
                blend_preserved_luminance(&src_gray, None, &mut actual_gray, alpha);
                ref_blend_gray(&src_gray, &mut expected_gray, alpha);
                assert_eq!(
                    actual_gray, expected_gray,
                    "gray {width}x{height} alpha {alpha_w}x{alpha_h} ({label})"
                );

                let mut actual_rgb = base_rgb.clone();
                let mut expected_rgb = base_rgb.clone();
                blend_preserved_color(&src_rgb, None, &mut actual_rgb, alpha);
                ref_blend_rgb(&src_rgb, &mut expected_rgb, alpha);
                assert_eq!(
                    actual_rgb, expected_rgb,
                    "rgb {width}x{height} alpha {alpha_w}x{alpha_h} ({label})"
                );
            }
        }
    }

    #[test]
    fn savgol_integer_kernels_match_float_coefficients_for_radii_1_to_4() {
        let kernels: [(usize, &[i32], i32); 3] = [
            (2, &SAVGOL_R2_WEIGHTS, SAVGOL_R2_DENOM),
            (3, &SAVGOL_R3_WEIGHTS, SAVGOL_R3_DENOM),
            (4, &SAVGOL_R4_WEIGHTS, SAVGOL_R4_DENOM),
        ];
        for (radius, weights, denom) in kernels {
            assert_eq!(weights.iter().sum::<i32>(), denom);
            let float_coeffs = smoothing_coefficients(radius, 2);
            let weight_sum: f64 = float_coeffs.iter().sum();
            assert_eq!(float_coeffs.len(), weights.len());
            for (&actual, &numerator) in float_coeffs.iter().zip(weights) {
                let rational = f64::from(numerator) / f64::from(denom);
                assert!(
                    (actual / weight_sum - rational).abs() < 1e-12,
                    "radius={radius}: float={} rational={rational}",
                    actual / weight_sum
                );
            }
        }
        let r1 = smoothing_coefficients(1, 2);
        let r1_sum: f64 = r1.iter().sum();
        for (index, &value) in r1.iter().enumerate() {
            assert!((value / r1_sum - f64::from(index == 1)).abs() < 1e-12);
        }
    }

    #[test]
    fn rgb_sampled_paper_calibration_matches_full_normalized_luminance() {
        // 700x600 forces sample_stride = 2 (> 1) to exercise strided sampling.
        let (width, height) = (700, 600);
        let mut luminance = GrayImage::new(width, height, 210);
        let mut rgb = RgbImage::new(width, height, [222, 204, 170]);
        let mut mask = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let shade = ((x * 24 / width) + (y * 16 / height)) as u8;
                let base_r = 228u8.saturating_sub(shade);
                let base_g = 210u8.saturating_sub(shade);
                let base_b = 176u8.saturating_sub(shade);
                let is_ink =
                    (x % 37 < 3 && y % 29 < 10) || (x > 220 && x < 340 && y > 180 && y < 300);
                let pixel = if x > 220 && x < 340 && y > 180 && y < 300 {
                    mask.set(x, y, true);
                    [40 + (x % 40) as u8, 95 + (y % 30) as u8, 175]
                } else if is_ink {
                    [35, 32, 28]
                } else {
                    [base_r, base_g, base_b]
                };
                rgb.set(x, y, pixel);
                luminance.set(
                    x,
                    y,
                    ((u32::from(pixel[0]) * 77
                        + u32::from(pixel[1]) * 150
                        + u32::from(pixel[2]) * 29
                        + 128)
                        >> 8) as u8,
                );
            }
        }

        let preparation = prepare_illumination(&luminance);
        let surface_model = paper_background_model(preparation, Some(&mask));
        let recon_model = BackgroundModel::Reconstruction {
            image: luminance.downscale_to_fit(120, 120),
            floor: 96.0,
        };

        for (label, model) in [
            ("surface", &surface_model),
            ("reconstruction", &recon_model),
        ] {
            for exclusion in [None, Some(&mask)] {
                let base_rgb = normalize_rgb_with_model(&rgb, model);
                let mut expected_rgb = base_rgb.clone();
                let mut full_lum = normalize_with_model(&luminance, model);
                calibrate_paper_field(&mut full_lum, Some(&mut expected_rgb), exclusion, None);

                let mut actual_rgb = base_rgb;
                calibrate_rgb_paper_field_from_model(&luminance, model, &mut actual_rgb, exclusion);
                assert_eq!(
                    actual_rgb,
                    expected_rgb,
                    "model={label} masked={}",
                    exclusion.is_some()
                );
            }
        }
    }
}
