//! Matched-canvas planning and raster placement geometry.
use crate::bw::binary_to_gray;
use crate::bw::paper_reference;
use crate::domain::geometry::PageHalf;
use crate::domain::options::OutputMode;
use crate::engine::render::{CleanupMetadata, MatchedCanvasPolicy, PdfImagePlacement};
use crate::engine::render::{CleanupRaster, CleanupResult, CleanupWarningEvent, WarningExtentUnit};
use crate::io::png::RgbImage;
use crate::protocol::manifest_v3::DocumentCanvas;
use crate::{CleanupOptions, OrthogonalRotation};
use evb_native_support::{NativeError, NativeErrorCode};
use scan_primitives::parallel::prelude::*;
use scan_primitives::{BinaryImage, GrayImage};
use std::borrow::Cow;
use std::collections::HashMap;

pub(crate) const FOLD_TAIL_NEAR_PAPER_FLOOR: u8 = 250;

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum CanvasWarning {
    MatchedCanvasContentFitted {
        content_width: f64,
        content_height: f64,
        inner_width: f64,
        inner_height: f64,
        document_canvas_width: Option<f64>,
        document_canvas_height: Option<f64>,
        scale_percent_tenths: Option<i64>,
    },
    MatchedCanvasMarginsReduced,
    MatchedCanvasMarginsUnavailable,
    MatchedCanvasPaperDownscaled {
        paper_scale: f64,
        document_canvas_width: f64,
        document_canvas_height: f64,
        paper_width: Option<f64>,
        paper_height: Option<f64>,
    },
    MatchedCanvasOpticalCenteringFallback,
    MatchedCanvasIntrinsicOverflow {
        left_px: usize,
        right_px: usize,
    },
    MatchedCanvasSpreadHeadroomTrimmed {
        top_px: usize,
    },
    MatchedCanvasFoldColumnsDiscarded {
        left_columns: usize,
        right_columns: usize,
    },
}

/// The background plate's resolution in placement units, capped at a physical
/// resolution.
pub(crate) fn layered_background_dpi(options: &CleanupOptions, confirmed_picture: bool) -> f64 {
    let max_dpi = if confirmed_picture { 300.0 } else { 200.0 };
    options
        .source_background_dpi()
        .min(options.dpi)
        .min(max_dpi)
        / options.placement_scale
}

pub(crate) fn background_canvas_dimensions(
    canvas: &DocumentCanvas,
    background_dpi: f64,
) -> (usize, usize) {
    let background_canvas = canvas.at_dpi(background_dpi);
    (background_canvas.width_px, background_canvas.height_px)
}

pub(crate) fn background_dimensions_to_publish(
    actual_width: usize,
    actual_height: usize,
    target_width: usize,
    target_height: usize,
) -> (usize, usize) {
    if actual_width == target_width && actual_height == target_height {
        (actual_width, actual_height)
    } else {
        (target_width, target_height)
    }
}

pub(crate) const CANVAS_GRID_TOLERANCE_PX: f64 = 1.0;
pub(crate) const PLACEMENT_CENTERING_BOUNDS_X: Option<(f64, f64)> = None;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct NearPaperEdgeRuns {
    pub(crate) left: usize,
    pub(crate) right: usize,
}

#[derive(Clone)]
pub(crate) struct GeometryOutput {
    pub(crate) options: CleanupOptions,
    pub(crate) source_page_index: usize,
    pub(crate) half: PageHalf,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) paper_width: f64,
    pub(crate) paper_height: f64,
    pub(crate) content_detected: bool,
    pub(crate) spread_content_top: Option<f64>,
    /// Rows above the content that are proven paper, on a spread leaf.
    pub(crate) top_paper_rows: usize,
    pub(crate) optical_content_bounds_x: Option<(f64, f64)>,
    pub(crate) fold_side_near_paper_run: usize,
    pub(crate) outer_near_paper_edge_runs: NearPaperEdgeRuns,
    /// A horizontal Ink anchor resolved onto this output's intrinsic raster.
    pub(crate) ink_anchor_x: Option<IntrinsicInkAnchor>,
}

/// A print-frame landmark on an output's intrinsic raster and its physical
/// offset from the usable canvas midpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IntrinsicInkAnchor {
    pub(crate) intrinsic_x: f64,
    pub(crate) target_offset_points: f64,
}

/// The horizontal anchor an Ink output places by, when its options carry one
/// and the render projected its landmark.
pub(crate) fn intrinsic_ink_anchor(
    options: &CleanupOptions,
    half: PageHalf,
    landmark_intrinsic_x: Option<f64>,
) -> Option<IntrinsicInkAnchor> {
    if options.placement_for(half) != crate::PageAlignment::Ink {
        return None;
    }
    let anchor = options.placement_anchor_for(half)?.x?;
    Some(IntrinsicInkAnchor {
        intrinsic_x: landmark_intrinsic_x?,
        target_offset_points: anchor.target_offset_points,
    })
}

struct GeometryOutputParts {
    options: CleanupOptions,
    source_page_index: usize,
    half: PageHalf,
    width: usize,
    height: usize,
    paper_width: f64,
    paper_height: f64,
    content_detected: bool,
    spread_content_top: Option<f64>,
    top_paper_rows: usize,
    optical_content_bounds_x: Option<(f64, f64)>,
    fold_side_near_paper_run: usize,
    outer_near_paper_edge_runs: NearPaperEdgeRuns,
    ink_anchor_x: Option<IntrinsicInkAnchor>,
}

impl GeometryOutput {
    fn from_parts(parts: GeometryOutputParts) -> Self {
        Self {
            options: parts.options,
            source_page_index: parts.source_page_index,
            half: parts.half,
            width: parts.width,
            height: parts.height,
            paper_width: parts.paper_width,
            paper_height: parts.paper_height,
            content_detected: parts.content_detected,
            spread_content_top: parts.spread_content_top,
            top_paper_rows: parts.top_paper_rows,
            optical_content_bounds_x: parts.optical_content_bounds_x,
            fold_side_near_paper_run: parts.fold_side_near_paper_run,
            outer_near_paper_edge_runs: parts.outer_near_paper_edge_runs,
            ink_anchor_x: parts.ink_anchor_x,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GeometryRaster {
    Gray(GrayImage),
    Bilevel(BinaryImage),
}

pub(crate) struct GeometryMixedLayers {
    pub(crate) foreground_mask: BinaryImage,
    pub(crate) foreground_alpha: Option<GrayImage>,
    pub(crate) background: GrayImage,
    pub(crate) color_background: Option<RgbImage>,
    pub(crate) source_mrc: bool,
}

pub(crate) enum GeometryRasterView<'a> {
    Gray(&'a GrayImage),
    Bilevel(&'a BinaryImage),
}

impl GeometryRasterView<'_> {
    fn to_gray(&self) -> Cow<'_, GrayImage> {
        match self {
            Self::Gray(image) => Cow::Borrowed(image),
            Self::Bilevel(image) => Cow::Owned(binary_to_gray(image)),
        }
    }
}

pub(crate) struct GeometryMixedLayersView<'a> {
    pub(crate) foreground_mask: &'a BinaryImage,
    pub(crate) foreground_alpha: Option<&'a GrayImage>,
    pub(crate) background: &'a GrayImage,
    pub(crate) color_background: Option<&'a RgbImage>,
}

pub(crate) struct GeometryPlaneView<'a> {
    pub(crate) image: GeometryRasterView<'a>,
    pub(crate) color_image: Option<&'a RgbImage>,
    pub(crate) picture_mask: Option<&'a BinaryImage>,
    pub(crate) tone_preservation_alpha: Option<&'a GrayImage>,
    pub(crate) mixed_layers: Option<GeometryMixedLayersView<'a>>,
    pub(crate) output_mode: OutputMode,
    pub(crate) half: PageHalf,
    pub(crate) fallback_content_top: Option<f64>,
}

pub(crate) fn compose_primary_raster(
    image: GeometryRaster,
    color_image: Option<RgbImage>,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> (GeometryRaster, Option<RgbImage>) {
    let image = match &image {
        GeometryRaster::Gray(image) => {
            GeometryRaster::Gray(materialize_gray_primary_on_canvas(image, placement, canvas))
        }
        GeometryRaster::Bilevel(image) => {
            GeometryRaster::Bilevel(materialize_binary_on_canvas(image, placement, canvas))
        }
    };
    let color_image = color_image.map(|color| {
        place_rgb_on_white_canvas_with_source_window(
            &resample_rgb_if_needed(&color, placement.content_width, placement.content_height),
            canvas.width_px,
            canvas.height_px,
            placement.materialization_left,
            placement.top,
            placement.materialization_source_offset_left,
            placement.materialization_source_offset_right,
            placement.intrinsic_overflow_top,
        )
    });
    (image, color_image)
}

pub(crate) fn compose_picture_mask(
    picture_mask: Option<BinaryImage>,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> Option<BinaryImage> {
    let picture_mask = picture_mask?;
    Some(materialize_binary_on_canvas(
        &picture_mask,
        placement,
        canvas,
    ))
}

fn materialize_binary_on_canvas(
    source: &BinaryImage,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> BinaryImage {
    if source.width() == placement.content_width
        && source.height() == placement.content_height
        && source.width() > 0
        && source.height() > 0
    {
        return place_binary_on_canvas_with_source_window(
            source,
            canvas.width_px,
            canvas.height_px,
            placement.materialization_left,
            placement.top,
            placement.materialization_source_offset_left,
            placement.materialization_source_offset_right,
            placement.intrinsic_overflow_top,
        );
    }
    let gray = binary_to_gray(source);
    let placed = place_on_white_canvas_with_source_window(
        &resample_bilevel(&gray, placement.content_width, placement.content_height),
        canvas.width_px,
        canvas.height_px,
        placement.materialization_left,
        placement.top,
        placement.materialization_source_offset_left,
        placement.materialization_source_offset_right,
        placement.intrinsic_overflow_top,
    );
    BinaryImage::from_fn_parallel(canvas.width_px, canvas.height_px, |x, y| {
        placed.get(x, y) < 128
    })
}

#[allow(clippy::too_many_arguments)]
fn place_binary_on_canvas_with_source_window(
    source: &BinaryImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    source_offset_x: usize,
    source_offset_right: usize,
    source_offset_y: usize,
) -> BinaryImage {
    assert!(
        left < width || source.width() == 0,
        "canvas placement offset {left} is outside width {width}"
    );
    assert!(
        top < height || source.height() == 0,
        "canvas placement offset {top} is outside height {height}"
    );
    assert!(
        source_offset_x <= source.width(),
        "canvas source offset {source_offset_x} is outside source width {}",
        source.width()
    );
    assert!(
        source_offset_y <= source.height(),
        "canvas source offset {source_offset_y} is outside source height {}",
        source.height()
    );
    assert!(
        source_offset_x.saturating_add(source_offset_right) <= source.width(),
        "canvas source window {source_offset_x}..-{} is outside source width {}",
        source_offset_right,
        source.width()
    );
    let copy_width = width.saturating_sub(left).min(
        source
            .width()
            .saturating_sub(source_offset_x)
            .saturating_sub(source_offset_right),
    );
    if copy_width == 0 || source.height() == 0 {
        return BinaryImage::new(width, height);
    }
    let src_wpl = source.words_per_line();
    let src_words = source.words();
    let dst_end = left + copy_width;
    let first_wx = left / 32;
    let last_wx = (dst_end - 1) / 32;
    BinaryImage::from_row_words(width, height, |y, dst_row| {
        let Some(source_y) = y
            .checked_sub(top)
            .and_then(|dy| dy.checked_add(source_offset_y))
            .filter(|&sy| sy < source.height())
        else {
            return;
        };
        let src_row = &src_words[source_y * src_wpl..(source_y + 1) * src_wpl];
        for (wx, dst_word) in dst_row
            .iter_mut()
            .enumerate()
            .skip(first_wx)
            .take(last_wx - first_wx + 1)
        {
            let word_start = wx * 32;
            let seg_start = word_start.max(left);
            let seg_end = (word_start + 32).min(dst_end);
            let seg_len = seg_end - seg_start;
            let dst_bit_off = seg_start - word_start;
            let src_bit_pos = source_offset_x + (seg_start - left);
            let src_wx = src_bit_pos / 32;
            let src_bit_off = src_bit_pos % 32;
            let hi = src_row[src_wx] << src_bit_off;
            let lo = if src_bit_off != 0 && src_wx + 1 < src_wpl {
                src_row[src_wx + 1] >> (32 - src_bit_off)
            } else {
                0
            };
            let mask = if seg_len == 32 {
                u32::MAX
            } else {
                u32::MAX << (32 - seg_len)
            };
            *dst_word |= ((hi | lo) & mask) >> dst_bit_off;
        }
    })
}

pub(crate) fn compose_tone_preservation_alpha(
    alpha: Option<GrayImage>,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> Option<GrayImage> {
    let alpha = alpha?;
    Some(place_on_gray_canvas_with_source_window(
        &resample_gray_if_needed(&alpha, placement.content_width, placement.content_height),
        canvas.width_px,
        canvas.height_px,
        placement.materialization_left,
        placement.top,
        0,
        placement.materialization_source_offset_left,
        placement.intrinsic_overflow_top,
        placement.materialization_source_offset_right,
    ))
}

pub(crate) fn restore_mixed_composite(
    layers: Option<GeometryMixedLayersView<'_>>,
) -> Option<(GeometryRaster, Option<RgbImage>)> {
    let layers = layers?;
    let mask = &layers.foreground_mask;
    let mut image = resample_gray_if_needed(layers.background, mask.width(), mask.height());
    let alpha = layers
        .foreground_alpha
        .as_ref()
        .map(|alpha| resample_gray_if_needed(alpha, mask.width(), mask.height()));
    let width = image.width();
    image
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, target) in row.iter_mut().enumerate() {
                if let Some(alpha) = alpha.as_ref() {
                    let opacity = alpha.get(x, y);
                    if opacity > 0 {
                        *target =
                            ((u16::from(*target) * u16::from(255 - opacity) + 127) / 255) as u8;
                    }
                } else if mask.get(x, y) {
                    *target = 0;
                }
            }
        });
    let color_image = layers.color_background.map(|background| {
        let mut color = resample_rgb_if_needed(background, mask.width(), mask.height());
        let row_bytes = color.width() * 3;
        color
            .data_mut()
            .par_chunks_mut(row_bytes)
            .enumerate()
            .for_each(|(y, row)| {
                for (x, target) in row.chunks_exact_mut(3).enumerate() {
                    if let Some(alpha) = alpha.as_ref() {
                        let opacity = alpha.get(x, y);
                        if opacity > 0 {
                            for channel in target {
                                *channel = ((u16::from(*channel) * u16::from(255 - opacity) + 127)
                                    / 255) as u8;
                            }
                        }
                    } else if mask.get(x, y) {
                        target.fill(0);
                    }
                }
            });
        color
    });
    Some((GeometryRaster::Gray(image), color_image))
}

pub(crate) fn compose_layers(
    picture_mask: Option<&BinaryImage>,
    mixed_layers: Option<GeometryMixedLayers>,
    options: &CleanupOptions,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> Option<GeometryMixedLayers> {
    let confirmed_picture = picture_mask.is_some_and(|mask| mask.count_black() > 0)
        && !mixed_layers
            .as_ref()
            .is_some_and(|layers| layers.source_mrc);
    let mut layers = mixed_layers?;
    layers.foreground_mask =
        materialize_binary_on_canvas(&layers.foreground_mask, placement, canvas);
    if let Some(alpha) = layers.foreground_alpha.as_ref() {
        layers.foreground_alpha = Some(place_on_gray_canvas_with_source_window(
            &resample_gray_if_needed(alpha, placement.content_width, placement.content_height),
            canvas.width_px,
            canvas.height_px,
            placement.materialization_left,
            placement.top,
            0,
            placement.materialization_source_offset_left,
            placement.intrinsic_overflow_top,
            placement.materialization_source_offset_right,
        ));
    }
    let background_dpi = layered_background_dpi(options, confirmed_picture);
    let (background_width, background_height) =
        background_canvas_dimensions(canvas, background_dpi);
    let scale_x = background_width as f64 / canvas.width_px.max(1) as f64;
    let scale_y = background_height as f64 / canvas.height_px.max(1) as f64;
    let content_width = ((placement.content_width as f64 * scale_x).round() as usize).max(1);
    let content_height = ((placement.content_height as f64 * scale_y).round() as usize)
        .max(1)
        .min(background_height);
    let left = (placement.materialization_left as f64 * scale_x).round() as usize;
    let source_offset_left = ((placement.materialization_source_offset_left as f64 * scale_x)
        .round() as usize)
        .min(content_width);
    let source_offset_right = ((placement.materialization_source_offset_right as f64 * scale_x)
        .round() as usize)
        .min(content_width.saturating_sub(source_offset_left));
    let top =
        ((placement.top as f64 * scale_y).round() as usize).min(background_height - content_height);
    layers.background = place_on_white_canvas_with_source_window(
        &resample_gray_if_needed(&layers.background, content_width, content_height),
        background_width,
        background_height,
        left,
        top,
        source_offset_left,
        source_offset_right,
        (placement.intrinsic_overflow_top as f64 * scale_y).round() as usize,
    );
    if let Some(color) = layers.color_background.as_ref() {
        layers.color_background = Some(place_rgb_on_white_canvas_with_source_window(
            &resample_rgb_if_needed(color, content_width, content_height),
            background_width,
            background_height,
            left,
            top,
            source_offset_left,
            source_offset_right,
            (placement.intrinsic_overflow_top as f64 * scale_y).round() as usize,
        ));
    }
    Some(layers)
}

/// A column or a row of the primary raster.
#[derive(Clone, Copy)]
enum RasterLine {
    Column(usize),
    Row(usize),
}

/// Whether any pixel of a primary-raster line, mapped onto a plane of another
/// size, satisfies `marked`.
fn line_has(
    line: RasterLine,
    primary: (usize, usize),
    plane: (usize, usize),
    marked: impl Fn(usize, usize) -> bool,
) -> bool {
    match line {
        RasterLine::Column(x) => {
            let (start, end) = mapped_column_range(x, primary.0, plane.0);
            (0..plane.1).any(|y| (start..end).any(|plane_x| marked(plane_x, y)))
        }
        RasterLine::Row(y) => {
            let (start, end) = mapped_column_range(y, primary.1, plane.1);
            (start..end).any(|plane_y| (0..plane.0).any(|x| marked(x, plane_y)))
        }
    }
}

/// Whether one line of the primary raster is paper in every plane the output
/// materializes.
fn line_is_paper_in_every_plane(
    planes: &GeometryPlaneView<'_>,
    gray: &GrayImage,
    line: RasterLine,
    near_paper_threshold: u8,
) -> bool {
    let primary = (gray.width(), gray.height());
    let dark_gray = |image: &GrayImage| {
        line_has(line, primary, (image.width(), image.height()), |x, y| {
            image.get(x, y) < near_paper_threshold
        })
    };
    let dark_color = |image: &RgbImage| {
        line_has(line, primary, (image.width(), image.height()), |x, y| {
            image
                .get(x, y)
                .iter()
                .any(|&sample| sample < near_paper_threshold)
        })
    };
    let set = |mask: &BinaryImage| {
        line_has(line, primary, (mask.width(), mask.height()), |x, y| {
            mask.get(x, y)
        })
    };
    let opaque = |alpha: &GrayImage| {
        line_has(line, primary, (alpha.width(), alpha.height()), |x, y| {
            alpha.get(x, y) > 0
        })
    };
    if dark_gray(gray) {
        return false;
    }
    if planes.output_mode == OutputMode::Bw {
        return true;
    }
    !(planes.color_image.is_some_and(dark_color)
        || planes.mixed_layers.as_ref().is_some_and(|layers| {
            set(layers.foreground_mask)
                || layers.foreground_alpha.is_some_and(opaque)
                || dark_gray(layers.background)
                || layers.color_background.is_some_and(dark_color)
        })
        || planes.picture_mask.is_some_and(set)
        || planes.tone_preservation_alpha.is_some_and(opaque))
}

fn edge_near_paper_run_with_reference(
    planes: &GeometryPlaneView<'_>,
    edge: HorizontalEdge,
    gray: &GrayImage,
    near_paper_threshold: u8,
) -> usize {
    edge_column_order(gray.width(), edge)
        .take_while(|&x| {
            line_is_paper_in_every_plane(planes, gray, RasterLine::Column(x), near_paper_threshold)
        })
        .count()
}

fn outer_near_paper_edge_runs_with_reference(
    planes: &GeometryPlaneView<'_>,
    gray: &GrayImage,
    near_paper_threshold: u8,
) -> NearPaperEdgeRuns {
    match planes.half {
        PageHalf::Left => NearPaperEdgeRuns {
            left: edge_near_paper_run_with_reference(
                planes,
                HorizontalEdge::Left,
                gray,
                near_paper_threshold,
            ),
            right: 0,
        },
        PageHalf::Right => NearPaperEdgeRuns {
            left: 0,
            right: edge_near_paper_run_with_reference(
                planes,
                HorizontalEdge::Right,
                gray,
                near_paper_threshold,
            ),
        },
        PageHalf::Full => NearPaperEdgeRuns {
            left: edge_near_paper_run_with_reference(
                planes,
                HorizontalEdge::Left,
                gray,
                near_paper_threshold,
            ),
            right: edge_near_paper_run_with_reference(
                planes,
                HorizontalEdge::Right,
                gray,
                near_paper_threshold,
            ),
        },
    }
}

pub(crate) fn paper_edge_runs(planes: &GeometryPlaneView<'_>) -> (usize, NearPaperEdgeRuns) {
    if planes.output_mode == OutputMode::Bw {
        if let GeometryRasterView::Bilevel(binary) = planes.image {
            let width = binary.width();
            let total = width.saturating_mul(binary.height());
            let target = total.saturating_sub(1).saturating_mul(3) / 4;
            let (left_run, right_run) = if total == 0 || binary.count_black() > target {
                (width, width)
            } else {
                match binary.black_bounds() {
                    None => (width, width),
                    Some((min_x, _, max_x, _)) => (min_x, width - 1 - max_x),
                }
            };
            let outer = match planes.half {
                PageHalf::Left => NearPaperEdgeRuns {
                    left: left_run,
                    right: 0,
                },
                PageHalf::Right => NearPaperEdgeRuns {
                    left: 0,
                    right: right_run,
                },
                PageHalf::Full => NearPaperEdgeRuns {
                    left: left_run,
                    right: right_run,
                },
            };
            let fold = match planes.half {
                PageHalf::Left => right_run,
                PageHalf::Right => left_run,
                PageHalf::Full => 0,
            };
            return (fold, outer);
        }
    }
    let gray = planes.image.to_gray();
    let near_paper_threshold = paper_reference(&gray).min(FOLD_TAIL_NEAR_PAPER_FLOOR);
    let outer = outer_near_paper_edge_runs_with_reference(planes, &gray, near_paper_threshold);
    let fold = match planes.half {
        PageHalf::Left => edge_near_paper_run_with_reference(
            planes,
            HorizontalEdge::Right,
            &gray,
            near_paper_threshold,
        ),
        PageHalf::Right => edge_near_paper_run_with_reference(
            planes,
            HorizontalEdge::Left,
            &gray,
            near_paper_threshold,
        ),
        PageHalf::Full => 0,
    };
    (fold, outer)
}

/// Rows from the top that are paper in every plane the output materializes,
/// under the same threshold as [`paper_edge_runs`]. These are the only rows a
/// spread anchor may trim.
pub(crate) fn top_paper_rows(planes: &GeometryPlaneView<'_>) -> usize {
    if planes.output_mode == OutputMode::Bw {
        if let GeometryRasterView::Bilevel(binary) = planes.image {
            let wpl = binary.words_per_line();
            let words = binary.words();
            return (0..binary.height())
                .take_while(|&y| words[y * wpl..(y + 1) * wpl].iter().all(|&w| w == 0))
                .count();
        }
    }
    // A leaf whose 75th-percentile luminance is dark has no bright paper
    // ground, so rows above the anchor cannot be proven to be blank paper.
    const MIN_PROVEN_PAPER_REFERENCE: u8 = 128;
    let gray = planes.image.to_gray();
    let reference = paper_reference(&gray);
    if reference < MIN_PROVEN_PAPER_REFERENCE {
        return 0;
    }
    let near_paper_threshold = reference.min(FOLD_TAIL_NEAR_PAPER_FLOOR);
    (0..gray.height())
        .take_while(|&y| {
            line_is_paper_in_every_plane(planes, &gray, RasterLine::Row(y), near_paper_threshold)
        })
        .count()
}

pub(crate) fn content_ownership(planes: &GeometryPlaneView<'_>) -> Option<BinaryImage> {
    let mut ownership = match &planes.image {
        GeometryRasterView::Gray(_) => None,
        GeometryRasterView::Bilevel(image) => Some((*image).clone()),
    };
    if planes.output_mode == OutputMode::Bw {
        return ownership;
    }
    if let Some(picture_mask) = planes.picture_mask.as_ref() {
        ownership = Some(match ownership {
            Some(existing) => existing.or(picture_mask),
            None => (*picture_mask).clone(),
        });
    }
    if let Some(foreground_mask) = planes
        .mixed_layers
        .as_ref()
        .map(|layers| &layers.foreground_mask)
    {
        ownership = Some(match ownership {
            Some(existing) => existing.or(foreground_mask),
            None => (*foreground_mask).clone(),
        });
    }
    if let Some(tone_alpha) = planes.tone_preservation_alpha.as_ref() {
        let tone_owner =
            BinaryImage::from_fn_parallel(tone_alpha.width(), tone_alpha.height(), |x, y| {
                tone_alpha.get(x, y) > 0
            });
        ownership = Some(match ownership {
            Some(existing) => existing.or(&tone_owner),
            None => tone_owner,
        });
    }
    ownership
}

pub(crate) fn planes_optical_content_bounds_x(
    planes: &GeometryPlaneView<'_>,
) -> Option<(f64, f64)> {
    if planes.output_mode == OutputMode::Bw {
        return match &planes.image {
            GeometryRasterView::Gray(_) => None,
            GeometryRasterView::Bilevel(image) => optical_binary_bounds_x(image),
        };
    }
    content_ownership(planes)
        .as_ref()
        .and_then(optical_binary_bounds_x)
}

pub(crate) fn spread_content_top(planes: &GeometryPlaneView<'_>) -> Option<f64> {
    let raster_top = match &planes.image {
        GeometryRasterView::Gray(gray) => gray_content_bounds_y(gray).map(|(top, _)| top),
        GeometryRasterView::Bilevel(binary) => binary_content_top_y(binary),
    };
    let layered_top = planes
        .mixed_layers
        .as_ref()
        .and_then(|layers| gray_content_bounds_y(layers.background).map(|(top, _)| top));
    [raster_top, layered_top]
        .into_iter()
        .flatten()
        .min_by(f64::total_cmp)
        .or(planes.fallback_content_top)
}

fn binary_content_top_y(binary: &BinaryImage) -> Option<f64> {
    const MINIMUM_ROW_PIXELS: usize = 3;
    let wpl = binary.words_per_line();
    let words = binary.words();
    for y in 0..binary.height() {
        let mut row_pixels = 0usize;
        for &word in &words[y * wpl..(y + 1) * wpl] {
            row_pixels += word.count_ones() as usize;
            if row_pixels >= MINIMUM_ROW_PIXELS {
                return Some(y as f64);
            }
        }
    }
    None
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CanvasPlacement {
    pub(crate) content_width: usize,
    pub(crate) content_height: usize,
    pub(crate) left: usize,
    pub(crate) top: usize,
    /// Requested physical margin inset on the final canvas grid.
    pub(crate) requested_margins: [usize; 4],
    /// The horizontal placement was chosen from the transformed optical
    /// content box.
    pub(crate) optical_content_centered: bool,
    /// Optical bounds were available, but could not fit inside the requested
    /// canvas margins. The caller keeps raster alignment and publishes a
    /// page-level warning instead of silently losing the reason.
    pub(crate) optical_content_fit_failed: bool,
    pub(crate) optical_content_bounds_x: Option<(f64, f64)>,
    pub(crate) intrinsic_overflow_left: usize,
    pub(crate) intrinsic_overflow_right: usize,
    /// Source rows trimmed above the canvas origin by a spread-level anchor.
    /// This is white crop headroom, not content clipping: the effective
    /// signed placement remains available to the materializer while the
    /// public canvas offset stays non-negative.
    pub(crate) intrinsic_overflow_top: usize,
    /// Provably-paper source columns excluded at the fold edge. These stay in
    /// intrinsic coordinates; the materializer maps them onto its target grid.
    pub(crate) fold_trim_left: usize,
    pub(crate) fold_trim_right: usize,
    /// Fold-edge crop already scaled onto the canvas/materialization grid.
    pub(crate) fold_clip_left: usize,
    pub(crate) fold_clip_right: usize,
    /// Horizontal source window and destination after scaling. The public
    /// placement continues to describe the complete intrinsic raster so OCR
    /// and preview geometry retain the document's paper scale.
    pub(crate) materialization_left: usize,
    pub(crate) materialization_source_offset_left: usize,
    pub(crate) materialization_source_offset_right: usize,
    pub(crate) margins_reduced: bool,
    pub(crate) margins_unavailable: bool,
    /// The page could not hold the document's scale and was fitted below it,
    /// which happens when margins push content past the paper it was measured
    /// on. Nothing is clipped; the page is simply smaller than its neighbours.
    pub(crate) overflow: bool,
    /// Uniform content fit scale applied when `overflow` is true (1.0 when unfitted).
    pub(crate) overflow_fit: f64,
    /// What the paper this output was cut from is worth on the canvas. Above 1
    /// a smaller sheet is resampled up to the document's scale, which is the
    /// point of matching; below 1 the sheet is larger than the rectangle the
    /// document was measured onto, so this page alone lands below that scale.
    pub(crate) paper_scale: f64,
    /// Placed against a caller-supplied ink anchor. The caller measured this
    /// leaf's ink and owns the document-wide vertical answer, so the spread
    /// equalizer must not re-anchor a pair containing such a leaf.
    pub(crate) ink_aligned: bool,
    /// The paper is larger than the canvas by more than the grid's rounding:
    /// the sheet was cut into fewer pages than the rectangle was measured for,
    /// so this page is letterboxed below the document's scale while the grid
    /// and every neighbouring page stay exactly as they were.
    pub(crate) undersized_paper: bool,
}

pub(crate) struct CanvasMetadataFacts {
    pub(crate) soft_margins_pixels: [usize; 4],
    pub(crate) canvas_overflow: bool,
}

impl CanvasPlacement {
    /// The PDF assembler accepts an unclipped rectangle in bottom-left page
    /// coordinates. Derive it from the same rounded edges as preview and OCR.
    /// Only the raster materializer can discard a fold or trim an overhang.
    pub(crate) fn pdf_image_rect(self, canvas: &DocumentCanvas) -> Option<PdfImagePlacement> {
        if self.materialization_source_offset_left != 0
            || self.materialization_source_offset_right != 0
            || self.intrinsic_overflow_top != 0
            || self.left + self.content_width > canvas.width_px
            || self.top + self.content_height > canvas.height_px
        {
            return None;
        }
        let points_x = canvas.width_points / canvas.width_px as f64;
        let points_y = canvas.height_points / canvas.height_px as f64;
        Some(PdfImagePlacement {
            x_points: self.left as f64 * points_x,
            y_points: (canvas.height_px - self.top - self.content_height) as f64 * points_y,
            width_points: self.content_width as f64 * points_x,
            height_points: self.content_height as f64 * points_y,
        })
    }
}

pub(crate) fn canvas_metadata_facts(
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> CanvasMetadataFacts {
    let effective_left = placement.left as isize - placement.intrinsic_overflow_left as isize;
    let effective_right = effective_left + placement.content_width as isize;
    let effective_top = placement.top as isize - placement.intrinsic_overflow_top as isize;
    let effective_bottom = effective_top + placement.content_height as isize;
    CanvasMetadataFacts {
        soft_margins_pixels: [
            effective_left.max(0) as usize,
            effective_top.max(0) as usize,
            (canvas.width_px as isize - effective_right).max(0) as usize,
            (canvas.height_px as isize - effective_bottom).max(0) as usize,
        ],
        canvas_overflow: placement.overflow
            || placement.intrinsic_overflow_left > 0
            || placement.intrinsic_overflow_right > 0
            || placement.intrinsic_overflow_top > 0,
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct CanvasFit {
    requested_margins: [usize; 4],
    margins_reduced: bool,
    margins_unavailable: bool,
    inner_width: usize,
    inner_height: usize,
    paper_scale: f64,
    pixel_scale: f64,
    overflow_fit: f64,
    overflow: bool,
    undersized_paper: bool,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FoldSideTrim {
    left: usize,
    right: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HorizontalEdge {
    Left,
    Right,
}

impl FoldSideTrim {
    fn total(self) -> usize {
        self.left.saturating_add(self.right)
    }

    fn effective_width(self, width: usize) -> usize {
        width.saturating_sub(self.total()).max(1)
    }
}
#[derive(Clone, Debug)]
pub(crate) struct SharedSpreadOverflowPlan {
    pub(crate) shared_fit: f64,
    pub(crate) trims: Vec<FoldSideTrim>,
}
pub(crate) fn matched_output_paper_dimensions_for(
    input_width: usize,
    input_height: usize,
    rotation: OrthogonalRotation,
    half: PageHalf,
) -> (f64, f64) {
    let swaps_axes = matches!(
        rotation,
        OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270
    );
    let (oriented_width, oriented_height) = if swaps_axes {
        (input_height, input_width)
    } else {
        (input_width, input_height)
    };
    let shares = if half == PageHalf::Full { 1.0 } else { 2.0 };
    (oriented_width as f64 / shares, oriented_height as f64)
}
/// Fit a detected upright crop on the same pixel grid as raster placement.
pub fn cropped_fit(
    canvas: DocumentCanvas,
    options: &CleanupOptions,
    width: f64,
    height: f64,
) -> f64 {
    let dpi = options.placement_dpi();
    let pixels = |points: f64| (points * dpi / 72.).round().max(1.) as usize;
    canvas_fit_for(
        pixels(width),
        pixels(height),
        width,
        height,
        true,
        options,
        &canvas.at_dpi(dpi),
    )
    .overflow_fit
}

/// Fit a retained, uncropped region on its own raster grid. The nominal
/// paper frame stays centered even when the cut was off center.
pub fn paper_region_fit(
    canvas: DocumentCanvas,
    dpi: f64,
    paper: (f64, f64),
    region: (usize, usize),
) -> (f64, f64) {
    let options = CleanupOptions {
        dpi,
        match_page_size: true,
        ..Default::default()
    };
    let fit = canvas_fit_for(
        region.0,
        region.1,
        paper.0,
        paper.1,
        false,
        &options,
        &canvas.at_dpi(dpi),
    );
    (fit.paper_scale, fit.overflow_fit)
}

pub(crate) fn canvas_fit_for(
    width: usize,
    height: usize,
    paper_width: f64,
    paper_height: f64,
    content_detected: bool,
    options: &CleanupOptions,
    canvas: &DocumentCanvas,
) -> CanvasFit {
    let configured_margins = if let Some(margins) = options.margins_pixels {
        margins.map(|pixels| {
            (pixels * canvas.dpi() / options.placement_dpi())
                .round()
                .max(0.0) as usize
        })
    } else {
        let scale = options.matched_margin_scale(canvas.width_points, canvas.height_points);
        options
            .margins_mm
            .map(crate::MarginsMm::values)
            .unwrap_or([0.0; 4])
            .map(|millimeters| (millimeters * canvas.dpi() * scale / 25.4).round() as usize)
    };
    let margins_unavailable = configured_margins.iter().any(|margin| *margin > 0)
        && (!content_detected || !options.crop_content);
    let mut requested_margins = if margins_unavailable {
        [0; 4]
    } else {
        configured_margins
    };
    let requested_before_fit = requested_margins;
    let fit_margin_axis = |leading: &mut usize, trailing: &mut usize, total: usize| {
        let sum = leading.saturating_add(*trailing);
        if sum < total || sum == 0 {
            return;
        }
        let available = total.saturating_sub(1);
        let fitted_leading =
            ((available as f64 * *leading as f64 / sum as f64).round() as usize).min(available);
        *leading = fitted_leading;
        *trailing = available - fitted_leading;
    };
    let [ref mut margin_left, ref mut margin_top, ref mut margin_right, ref mut margin_bottom] =
        requested_margins;
    fit_margin_axis(margin_left, margin_right, canvas.width_px);
    fit_margin_axis(margin_top, margin_bottom, canvas.height_px);
    let margins_reduced = requested_margins != requested_before_fit;
    let cropped = options.crop_content && content_detected;
    let (paper_scale, undersized_paper) = if cropped {
        (1.0, false)
    } else {
        let paper_w = paper_width.max(1.0) / options.placement_dpi() * 72.0;
        let paper_h = paper_height.max(1.0) / options.placement_dpi() * 72.0;
        let scale = crate::engine::render::paper_fit(
            (canvas.width_points, canvas.height_points),
            (paper_w, paper_h),
        );
        let undersized = paper_w / canvas.width_points * canvas.width_px as f64
            > canvas.width_px as f64 + CANVAS_GRID_TOLERANCE_PX
            || paper_h / canvas.height_points * canvas.height_px as f64
                > canvas.height_px as f64 + CANVAS_GRID_TOLERANCE_PX;
        (scale, undersized)
    };
    let expected_w = canvas.width_points / 72.0 * options.placement_dpi();
    let dpi_scale =
        if cropped && (canvas.width_px as f64 - expected_w).abs() <= CANVAS_GRID_TOLERANCE_PX {
            1.0
        } else {
            canvas.dpi() / options.placement_dpi()
        };
    let pixel_scale = paper_scale * dpi_scale;
    let scaled_width = width as f64 * pixel_scale;
    let scaled_height = height as f64 * pixel_scale;
    if cropped && !margins_reduced {
        let absorb = (2.5 / 72.0 * options.placement_dpi()).max(CANVAS_GRID_TOLERANCE_PX);
        let absorb_axis = |leading: &mut usize, trailing: &mut usize, total: usize, scaled: f64| {
            let sum = *leading + *trailing;
            let inner = total.saturating_sub(sum).max(1);
            let needed = scaled.round() as usize;
            let limit = absorb.min((sum as f64 * 0.25).max(CANVAS_GRID_TOLERANCE_PX));
            if needed <= inner || needed > total || scaled > inner as f64 + limit {
                return;
            }
            let trim = needed - inner;
            let a = (trim / 2).min(*leading);
            let b = (trim - a).min(*trailing);
            *leading -= a + (trim - a - b).min(*leading - a);
            *trailing -= b;
        };
        let [ref mut ml, ref mut mt, ref mut mr, ref mut mb] = requested_margins;
        absorb_axis(ml, mr, canvas.width_px, scaled_width);
        absorb_axis(mt, mb, canvas.height_px, scaled_height);
    }
    // Ignore one pixel of grid rounding, but report actual whitespace
    // consumed to keep the content at full scale.
    let margins_reduced = margins_reduced
        || requested_before_fit
            .iter()
            .zip(requested_margins)
            .map(|(before, after)| before.saturating_sub(after))
            .sum::<usize>()
            > 1;
    let [margin_left, margin_top, margin_right, margin_bottom] = requested_margins;
    let inner_width = canvas
        .width_px
        .saturating_sub(margin_left + margin_right)
        .max(1);
    let inner_height = canvas
        .height_px
        .saturating_sub(margin_top + margin_bottom)
        .max(1);
    let overflow = scaled_width > inner_width as f64 + CANVAS_GRID_TOLERANCE_PX
        || scaled_height > inner_height as f64 + CANVAS_GRID_TOLERANCE_PX;
    let overflow_fit = if overflow {
        (inner_width as f64 / scaled_width.max(1.0))
            .min(inner_height as f64 / scaled_height.max(1.0))
    } else {
        1.0
    };
    CanvasFit {
        requested_margins,
        margins_reduced,
        margins_unavailable,
        inner_width,
        inner_height,
        paper_scale,
        pixel_scale,
        overflow_fit,
        overflow,
        undersized_paper,
    }
}
pub(crate) fn edge_column_order(
    width: usize,
    edge: HorizontalEdge,
) -> Box<dyn Iterator<Item = usize>> {
    match edge {
        HorizontalEdge::Left => Box::new(0..width),
        HorizontalEdge::Right => Box::new((0..width).rev()),
    }
}
#[cfg(test)]
pub(crate) fn edge_near_paper_run_in_gray(image: &GrayImage, edge: HorizontalEdge) -> usize {
    let near_paper_threshold = paper_reference(image).min(FOLD_TAIL_NEAR_PAPER_FLOOR);
    edge_column_order(image.width(), edge)
        .take_while(|&x| (0..image.height()).all(|y| image.get(x, y) >= near_paper_threshold))
        .count()
}
#[cfg(test)]
pub(crate) fn fold_side_near_paper_run_in_gray(image: &GrayImage, half: PageHalf) -> usize {
    match half {
        PageHalf::Left => edge_near_paper_run_in_gray(image, HorizontalEdge::Right),
        PageHalf::Right => edge_near_paper_run_in_gray(image, HorizontalEdge::Left),
        PageHalf::Full => 0,
    }
}
pub(crate) fn mapped_column_range(
    x: usize,
    source_width: usize,
    plane_width: usize,
) -> (usize, usize) {
    let start = x.saturating_mul(plane_width) / source_width.max(1);
    let end = (x + 1)
        .saturating_mul(plane_width)
        .div_ceil(source_width.max(1))
        .max(start + 1)
        .min(plane_width);
    (start.min(plane_width), end)
}
pub(crate) fn near_paper_edge_runs_with_fold_side(
    mut runs: NearPaperEdgeRuns,
    half: PageHalf,
    fold_side_run: usize,
) -> NearPaperEdgeRuns {
    match half {
        PageHalf::Left => runs.right = runs.right.max(fold_side_run),
        PageHalf::Right => runs.left = runs.left.max(fold_side_run),
        PageHalf::Full => {}
    }
    runs
}
pub(crate) fn fold_trim_for(
    width: usize,
    half: PageHalf,
    near_paper_run: usize,
    fit: CanvasFit,
) -> FoldSideTrim {
    if width <= 1 || !horizontal_overflow_requires_fold_scan(width, half, fit) {
        return FoldSideTrim::default();
    }
    let maximum_fitting_width = ((fit.inner_width as f64 + CANVAS_GRID_TOLERANCE_PX)
        / fit.pixel_scale.max(f64::EPSILON))
    .floor()
    .max(1.0) as usize;
    let needed = width.saturating_sub(maximum_fitting_width).min(width - 1);
    let trim = needed.min(near_paper_run).min(width - 1);
    match half {
        PageHalf::Left => FoldSideTrim {
            left: 0,
            right: trim,
        },
        PageHalf::Right => FoldSideTrim {
            left: trim,
            right: 0,
        },
        PageHalf::Full => FoldSideTrim::default(),
    }
}
pub(crate) fn horizontal_overflow_requires_fold_scan(
    width: usize,
    half: PageHalf,
    fit: CanvasFit,
) -> bool {
    matches!(half, PageHalf::Left | PageHalf::Right)
        && width as f64 * fit.pixel_scale > fit.inner_width as f64 + CANVAS_GRID_TOLERANCE_PX
}
pub(crate) fn shared_spread_overflow_fits_for_geometry_outputs(
    outputs: &[GeometryOutput],
    canvas: &DocumentCanvas,
) -> HashMap<usize, SharedSpreadOverflowPlan> {
    let mut by_source_page = HashMap::<usize, Vec<&GeometryOutput>>::new();
    for output in outputs {
        by_source_page
            .entry(output.source_page_index)
            .or_default()
            .push(output);
    }
    by_source_page
        .into_iter()
        .filter_map(|(source_page_index, pair)| {
            if pair.len() != 2
                || !pair.iter().any(|output| output.half == PageHalf::Left)
                || !pair.iter().any(|output| output.half == PageHalf::Right)
            {
                return None;
            }
            let trims = pair
                .iter()
                .map(|output| {
                    let fit = canvas_fit_for(
                        output.width,
                        output.height,
                        output.paper_width,
                        output.paper_height,
                        output.content_detected,
                        &output.options,
                        canvas,
                    );
                    fold_trim_for(
                        output.width,
                        output.half,
                        output.fold_side_near_paper_run,
                        fit,
                    )
                })
                .collect::<Vec<_>>();
            let shared_fit = pair
                .iter()
                .zip(&trims)
                .map(|(output, trim)| {
                    canvas_fit_for(
                        trim.effective_width(output.width),
                        output.height,
                        output.paper_width,
                        output.paper_height,
                        output.content_detected,
                        &output.options,
                        canvas,
                    )
                    .overflow_fit
                })
                .reduce(f64::min)?;
            Some((
                source_page_index,
                SharedSpreadOverflowPlan { shared_fit, trims },
            ))
        })
        .collect()
}

pub(crate) fn plan_canvas_placements(
    outputs: &[GeometryOutput],
    canvas: &DocumentCanvas,
) -> Vec<CanvasPlacement> {
    let shared_fits = shared_spread_overflow_fits_for_geometry_outputs(outputs, canvas);
    let mut trim_indices = HashMap::<usize, usize>::new();
    let mut placements = outputs
        .iter()
        .map(|output| {
            let trim_index = trim_indices.entry(output.source_page_index).or_default();
            let fold_trim = shared_fits
                .get(&output.source_page_index)
                .and_then(|plan| plan.trims.get(*trim_index).copied());
            *trim_index += 1;
            plan_canvas_placement_with_shared_fit(
                output,
                canvas,
                shared_fits.get(&output.source_page_index),
                fold_trim,
            )
        })
        .collect::<Vec<_>>();
    align_deferred_spread_vertical_placements(&mut placements, outputs, &shared_fits, canvas);
    placements
}

pub(crate) fn plan_canvas_placement_with_shared_fit(
    output: &GeometryOutput,
    canvas: &DocumentCanvas,
    shared_overflow_plan: Option<&SharedSpreadOverflowPlan>,
    shared_fold_trim: Option<FoldSideTrim>,
) -> CanvasPlacement {
    if shared_overflow_plan.is_none() {
        // Measured optical bounds are diagnostics. They must not cause the
        // crop to shift or authorize trimming on a single leaf.
        let mut placement = plan_canvas_placement(
            CanvasPlacementRequest {
                width: output.width,
                height: output.height,
                paper_width: output.paper_width,
                paper_height: output.paper_height,
                content_detected: output.content_detected,
                options: &output.options,
                half: output.half,
                optical_content_bounds_x: PLACEMENT_CENTERING_BOUNDS_X,
                shared_overflow_fit: None,
                fold_trim: FoldSideTrim::default(),
                outer_near_paper_runs: NearPaperEdgeRuns::default(),
                ink_anchor_x: output.ink_anchor_x,
            },
            canvas,
        );
        placement.optical_content_bounds_x = output.optical_content_bounds_x;
        return placement;
    }
    let fold_trim = shared_fold_trim.or_else(|| {
        shared_overflow_plan.map(|_| {
            let own_fit = canvas_fit_for(
                output.width,
                output.height,
                output.paper_width,
                output.paper_height,
                output.content_detected,
                &output.options,
                canvas,
            );
            fold_trim_for(
                output.width,
                output.half,
                output.fold_side_near_paper_run,
                own_fit,
            )
        })
    });
    let placement_near_paper_edge_runs = near_paper_edge_runs_with_fold_side(
        output.outer_near_paper_edge_runs,
        output.half,
        output.fold_side_near_paper_run,
    );
    let mut placement = plan_canvas_placement(
        CanvasPlacementRequest {
            width: output.width,
            height: output.height,
            paper_width: output.paper_width,
            paper_height: output.paper_height,
            content_detected: output.content_detected,
            options: &output.options,
            half: output.half,
            optical_content_bounds_x: PLACEMENT_CENTERING_BOUNDS_X,
            shared_overflow_fit: shared_overflow_plan.map(|plan| plan.shared_fit),
            fold_trim: fold_trim.unwrap_or_default(),
            outer_near_paper_runs: placement_near_paper_edge_runs,
            ink_anchor_x: output.ink_anchor_x,
        },
        canvas,
    );
    placement.optical_content_bounds_x = output.optical_content_bounds_x;
    placement
}
#[cfg(test)]
pub(crate) fn plan_canvas_placement_for(
    width: usize,
    height: usize,
    paper_width: f64,
    paper_height: f64,
    content_detected: bool,
    options: &CleanupOptions,
    half: PageHalf,
    canvas: &DocumentCanvas,
) -> CanvasPlacement {
    plan_canvas_placement_for_with_optical_center(
        width,
        height,
        paper_width,
        paper_height,
        content_detected,
        options,
        half,
        canvas,
        None,
    )
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_canvas_placement_for_with_optical_center(
    width: usize,
    height: usize,
    paper_width: f64,
    paper_height: f64,
    content_detected: bool,
    options: &CleanupOptions,
    half: PageHalf,
    canvas: &DocumentCanvas,
    optical_content_bounds_x: Option<(f64, f64)>,
) -> CanvasPlacement {
    plan_canvas_placement_for_with_optical_center_and_fit(
        width,
        height,
        paper_width,
        paper_height,
        content_detected,
        options,
        half,
        canvas,
        optical_content_bounds_x,
        None,
    )
}
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_canvas_placement_for_with_optical_center_and_fit(
    width: usize,
    height: usize,
    paper_width: f64,
    paper_height: f64,
    content_detected: bool,
    options: &CleanupOptions,
    half: PageHalf,
    canvas: &DocumentCanvas,
    optical_content_bounds_x: Option<(f64, f64)>,
    shared_overflow_fit: Option<f64>,
) -> CanvasPlacement {
    plan_canvas_placement(
        CanvasPlacementRequest {
            width,
            height,
            paper_width,
            paper_height,
            content_detected,
            options,
            half,
            optical_content_bounds_x,
            shared_overflow_fit,
            fold_trim: FoldSideTrim::default(),
            outer_near_paper_runs: NearPaperEdgeRuns::default(),
            ink_anchor_x: None,
        },
        canvas,
    )
}
pub(crate) struct CanvasPlacementRequest<'a> {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) paper_width: f64,
    pub(crate) paper_height: f64,
    pub(crate) content_detected: bool,
    pub(crate) options: &'a CleanupOptions,
    pub(crate) half: PageHalf,
    pub(crate) optical_content_bounds_x: Option<(f64, f64)>,
    pub(crate) shared_overflow_fit: Option<f64>,
    pub(crate) fold_trim: FoldSideTrim,
    pub(crate) outer_near_paper_runs: NearPaperEdgeRuns,
    pub(crate) ink_anchor_x: Option<IntrinsicInkAnchor>,
}

pub(crate) fn plan_canvas_placement(
    request: CanvasPlacementRequest<'_>,
    canvas: &DocumentCanvas,
) -> CanvasPlacement {
    let CanvasPlacementRequest {
        width,
        height,
        paper_width,
        paper_height,
        content_detected,
        options,
        half,
        optical_content_bounds_x,
        shared_overflow_fit,
        fold_trim,
        outer_near_paper_runs,
        ink_anchor_x,
    } = request;
    let effective_width = fold_trim.effective_width(width);
    let CanvasFit {
        requested_margins,
        margins_reduced,
        margins_unavailable,
        inner_width,
        inner_height,
        paper_scale,
        pixel_scale,
        overflow_fit,
        overflow: own_overflow,
        undersized_paper,
    } = canvas_fit_for(
        effective_width,
        height,
        paper_width,
        paper_height,
        content_detected,
        options,
        canvas,
    );
    let [margin_left, margin_top, margin_right, _margin_bottom] = requested_margins;
    let fit = shared_overflow_fit
        .map(|shared| shared.clamp(0.0, 1.0).min(overflow_fit))
        .unwrap_or(overflow_fit);
    let scaled_width = width as f64 * pixel_scale * fit;
    let scaled_height = height as f64 * pixel_scale * fit;
    let overflow = own_overflow || fit < 1.0;
    // Keep the complete intrinsic width at the paper scale. Only the proven
    // fold-side window is omitted by the materializer; retaining the full
    // scaled extent here keeps preview, OCR, and source text geometry honest.
    let content_width = if fold_trim.total() > 0 {
        (scaled_width.round() as usize).max(1)
    } else {
        // The zero-trim path remains byte-for-byte compatible with the shared
        // overflow fit: its raster is already wholly represented by the
        // fitted inner box, including the one-pixel grid tolerance.
        (scaled_width.round() as usize).clamp(1, inner_width)
    };
    let content_height = (scaled_height.round() as usize).clamp(1, inner_height);
    let scaled_boundary = |source_x: usize| {
        ((source_x.min(width) as f64 * pixel_scale * fit).round() as usize).min(content_width)
    };
    let fold_clip_left = scaled_boundary(fold_trim.left);
    let retained_right = scaled_boundary(width.saturating_sub(fold_trim.right));
    let fold_clip_right = content_width.saturating_sub(retained_right);
    let effective_content_width = content_width
        .saturating_sub(fold_clip_left)
        .saturating_sub(fold_clip_right)
        .max(1);
    // Paper geometry owns scale; the intrinsic cleaned raster owns placement.
    // Keeping source crop coordinates out of this calculation makes native
    // final output follow the same Content placement contract as preview and
    // lossless output: align the raster inside the requested margin box.
    let alignment = options.placement_for(half);
    let (aligned_x, mut aligned_y) = alignment.offset(
        inner_width.saturating_sub(effective_content_width),
        inner_height.saturating_sub(content_height),
    );
    // Ink placement puts this leaf's content at the height the caller measured
    // its ink at, and nowhere else: horizontally it is centred exactly like
    // `top-center`, and the paper scale and the overflow fit above stay
    // exactly as any other alignment planned them, so an anchored page is
    // never resampled differently from the document it belongs to.
    // Only a vertical anchor aligns this leaf's ink; a horizontal-only leaf
    // keeps the deferred spread-top behaviour.
    let raw_ink_anchor = matches!(alignment, crate::PageAlignment::Ink)
        .then(|| options.placement_anchor_for(half))
        .flatten()
        .and_then(|anchor| anchor.y_normalized);
    // An anchored uncut landscape sheet letterboxed onto a portrait matched
    // canvas has large vertical slack; center it vertically instead of pinning
    // it to the top of the portrait page. Unanchored Ink placement keeps its
    // TopCenter fallback, and wide crops on portrait sheets stay anchored.
    let letterboxed_landscape_sheet = raw_ink_anchor.is_some()
        && half == PageHalf::Full
        && (overflow || (undersized_paper && !options.crop_content))
        && paper_width > paper_height
        && canvas.height_px > canvas.width_px;
    let ink_anchor = raw_ink_anchor.filter(|_| !letterboxed_landscape_sheet);
    if letterboxed_landscape_sheet {
        aligned_y = inner_height.saturating_sub(content_height) / 2;
    } else if let Some(y_normalized) = ink_anchor {
        aligned_y = ((y_normalized * inner_height as f64).round().max(0.0) as usize)
            .min(inner_height.saturating_sub(content_height));
    }
    let target_center = margin_left as f64 + inner_width as f64 / 2.0;
    // Keep the effective source origin signed. Optical centering may place a
    // retained white raster tail just outside the canvas; clamping that
    // origin to zero would leave the optical box visibly off-center and make
    // the clipped source pixels impossible to account for in metadata.
    let retained_left = margin_left as isize + aligned_x as isize;
    let mut effective_left = retained_left - fold_clip_left as isize;
    let mut optical_content_centered = false;
    let mut optical_content_fit_failed = false;
    let centering_bounds = optical_content_bounds_x.filter(|(left, right)| {
        left.is_finite()
            && right.is_finite()
            && *left >= 0.0
            && *left < *right
            && *right <= width.max(1) as f64
            && matches!(
                alignment,
                crate::PageAlignment::TopCenter
                    | crate::PageAlignment::Center
                    | crate::PageAlignment::BottomCenter
                    | crate::PageAlignment::Ink
            )
    });
    let scale = content_width as f64 / width.max(1) as f64;
    let usable = (
        margin_left as f64,
        canvas.width_px as f64 - margin_right as f64,
    );
    // A print-frame landmark owns the horizontal origin when it fits: its
    // retained content, less proven paper, stays inside the margins. The
    // optical centre is the fallback and never runs again after it.
    let anchored_left = ink_anchor_x
        .filter(|_| matches!(alignment, crate::PageAlignment::Ink))
        .and_then(|anchor| {
            let offset = anchor.target_offset_points * canvas.width_px as f64
                / canvas.width_points.max(f64::EPSILON);
            crate::engine::ink_placement::HorizontalAnchor {
                target: crate::engine::ink_placement::frame_target(usable, offset),
                scale,
                anchor: anchor.intrinsic_x,
                retained: (
                    fold_trim.left.max(outer_near_paper_runs.left) as f64,
                    width.saturating_sub(fold_trim.right.max(outer_near_paper_runs.right)) as f64,
                ),
                limits: usable,
            }
            .origin_on_grid()
        });
    if let Some(origin) = anchored_left {
        effective_left = origin;
    } else if let Some((optical_left, optical_right)) = centering_bounds {
        // Constrain the optical box to the requested margins. A retained
        // white raster tail may overhang the canvas, but the optical box may
        // not; an impossible box is reported and keeps the ordinary raster
        // alignment instead of inventing a placement that destroys a leaf.
        let optical = crate::engine::ink_placement::HorizontalAnchor {
            target: target_center,
            scale,
            anchor: (optical_left + optical_right) * 0.5,
            retained: (optical_left, optical_right),
            limits: usable,
        }
        .origin_on_grid()
        .filter(|_| usable.1 - optical_right * scale >= 0.0);
        match optical {
            Some(candidate) => {
                optical_content_centered = candidate != effective_left;
                effective_left = candidate;
            }
            None => optical_content_fit_failed = true,
        }
    }
    // Preserve a signed optical origin only when every overhung column is
    // proven paper across every materialized plane. Otherwise slide the
    // retained interval back inside exactly as before: conservation outranks
    // centering when even one sample could be writing.
    let proven_left_overhang = scaled_boundary(outer_near_paper_runs.left);
    let proven_right_overhang = content_width.saturating_sub(scaled_boundary(
        width.saturating_sub(outer_near_paper_runs.right),
    ));
    let retained_left_from_source = effective_left + fold_clip_left as isize;
    let retained_right_from_source = effective_left + retained_right as isize;
    if retained_left_from_source < 0 && (-retained_left_from_source) as usize > proven_left_overhang
    {
        effective_left -= retained_left_from_source;
    } else if retained_right_from_source > canvas.width_px as isize
        && (retained_right_from_source - canvas.width_px as isize) as usize > proven_right_overhang
    {
        effective_left -= retained_right_from_source - canvas.width_px as isize;
    }
    let top = margin_top + aligned_y;
    let intrinsic_overflow_left = if effective_left < 0 {
        (-effective_left) as usize
    } else {
        0
    };
    let left = effective_left.max(0) as usize;
    let intrinsic_overflow_right = (effective_left + content_width as isize)
        .saturating_sub(canvas.width_px as isize)
        .max(0) as usize;
    CanvasPlacement {
        content_width,
        content_height,
        left,
        top,
        requested_margins,
        optical_content_centered,
        optical_content_fit_failed,
        optical_content_bounds_x,
        intrinsic_overflow_left,
        intrinsic_overflow_right,
        intrinsic_overflow_top: 0,
        fold_trim_left: fold_trim.left,
        fold_trim_right: fold_trim.right,
        fold_clip_left,
        fold_clip_right,
        materialization_left: (effective_left + fold_clip_left as isize).max(0) as usize,
        materialization_source_offset_left: fold_clip_left.max(intrinsic_overflow_left),
        materialization_source_offset_right: fold_clip_right.max(intrinsic_overflow_right),
        margins_reduced,
        margins_unavailable,
        overflow,
        overflow_fit: fit,
        ink_aligned: ink_anchor.is_some(),
        paper_scale,
        undersized_paper,
    }
}
pub(crate) fn canvas_placement_warning_events(
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
    content_box_detected: bool,
) -> Vec<CanvasWarning> {
    let mut events = Vec::new();
    let scale =
        crate::engine::render::matched_output_scale(placement.paper_scale, placement.overflow_fit);
    if placement.overflow && !placement.undersized_paper {
        let [margin_left, margin_top, margin_right, margin_bottom] = placement.requested_margins;
        let inner_width = canvas
            .width_px
            .saturating_sub(margin_left)
            .saturating_sub(margin_right)
            .max(1);
        let inner_height = canvas
            .height_px
            .saturating_sub(margin_top)
            .saturating_sub(margin_bottom)
            .max(1);
        events.push(CanvasWarning::MatchedCanvasContentFitted {
            content_width: placement.content_width as f64,
            content_height: placement.content_height as f64,
            inner_width: inner_width as f64,
            inner_height: inner_height as f64,
            document_canvas_width: Some(canvas.width_px as f64),
            document_canvas_height: Some(canvas.height_px as f64),
            scale_percent_tenths: (scale < 1.0)
                .then(|| crate::engine::render::fitted_percent_tenths(scale)),
        });
    }
    if placement.intrinsic_overflow_left > 0 || placement.intrinsic_overflow_right > 0 {
        events.push(CanvasWarning::MatchedCanvasIntrinsicOverflow {
            left_px: placement.intrinsic_overflow_left,
            right_px: placement.intrinsic_overflow_right,
        });
    }
    if placement.intrinsic_overflow_top > 0 {
        events.push(CanvasWarning::MatchedCanvasSpreadHeadroomTrimmed {
            top_px: placement.intrinsic_overflow_top,
        });
    }
    if placement.fold_trim_left > 0 || placement.fold_trim_right > 0 {
        events.push(CanvasWarning::MatchedCanvasFoldColumnsDiscarded {
            left_columns: placement.fold_trim_left,
            right_columns: placement.fold_trim_right,
        });
    }
    if placement.optical_content_fit_failed && content_box_detected {
        events.push(CanvasWarning::MatchedCanvasOpticalCenteringFallback);
    }
    if placement.margins_reduced {
        events.push(CanvasWarning::MatchedCanvasMarginsReduced);
    }
    if placement.margins_unavailable {
        events.push(CanvasWarning::MatchedCanvasMarginsUnavailable);
    }
    if placement.undersized_paper {
        events.push(CanvasWarning::MatchedCanvasPaperDownscaled {
            paper_scale: scale,
            document_canvas_width: canvas.width_px as f64,
            document_canvas_height: canvas.height_px as f64,
            paper_width: None,
            paper_height: None,
        });
    }
    events
}
pub(crate) fn materialize_gray_primary_on_canvas(
    source: &GrayImage,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) -> GrayImage {
    place_on_white_canvas_with_source_window(
        &resample_gray_if_needed(source, placement.content_width, placement.content_height),
        canvas.width_px,
        canvas.height_px,
        placement.materialization_left,
        placement.top,
        placement.materialization_source_offset_left,
        placement.materialization_source_offset_right,
        placement.intrinsic_overflow_top,
    )
}
pub(crate) fn resample_gray_if_needed(
    source: &GrayImage,
    width: usize,
    height: usize,
) -> GrayImage {
    if source.width() == width && source.height() == height {
        source.clone()
    } else {
        source.resample_to_dimensions(width, height)
    }
}
pub(crate) fn resample_rgb_if_needed(source: &RgbImage, width: usize, height: usize) -> RgbImage {
    if source.width() == width && source.height() == height {
        source.clone()
    } else {
        source.resample_to_dimensions(width, height)
    }
}
pub(crate) fn align_deferred_spread_vertical_placements<T>(
    placements: &mut [CanvasPlacement],
    outputs: &[GeometryOutput],
    shared_spread_fits: &HashMap<usize, T>,
    canvas: &DocumentCanvas,
) {
    if placements.len() != outputs.len() {
        return;
    }
    for source_page_index in shared_spread_fits.keys() {
        let pair = outputs
            .iter()
            .enumerate()
            .filter(|(_, output)| output.source_page_index == *source_page_index)
            .collect::<Vec<_>>();
        if pair.len() != 2
            || !pair.iter().any(|(_, output)| output.half == PageHalf::Left)
            || !pair
                .iter()
                .any(|(_, output)| output.half == PageHalf::Right)
            || pair
                .iter()
                .any(|(_, output)| output.options.placement_override_for(output.half).is_some())
        {
            continue;
        }
        let mut pair_placements = vec![
            Some((placements[pair[0].0], *canvas)),
            Some((placements[pair[1].0], *canvas)),
        ];
        align_spread_vertical_placements(
            &mut pair_placements,
            &[pair[0].1.height, pair[1].1.height],
            &[pair[0].1.spread_content_top, pair[1].1.spread_content_top],
            &[pair[0].1.top_paper_rows, pair[1].1.top_paper_rows],
            canvas,
        );
        for ((index, _), aligned) in pair.into_iter().zip(pair_placements) {
            let Some((placement, _)) = aligned else {
                continue;
            };
            placements[index] = placement;
        }
    }
}
pub(crate) fn validate_canvas_for_options(
    width: usize,
    height: usize,
    options: &CleanupOptions,
) -> Result<(), NativeError> {
    let pixels = (width as u64).saturating_mul(height as u64);
    if width > options.max_dimension as usize
        || height > options.max_dimension as usize
        || pixels > options.max_pixels
    {
        return Err(NativeError::new(
            NativeErrorCode::TooLarge,
            format!("Uniform page canvas {width}x{height} exceeds cleanup guardrails"),
        ));
    }
    Ok(())
}

pub(crate) fn matched_canvas_for_options(
    document_canvas: DocumentCanvas,
    options: &CleanupOptions,
) -> Result<DocumentCanvas, NativeError> {
    let canvas = document_canvas.at_dpi(options.placement_dpi());
    validate_canvas_for_options(canvas.width_px, canvas.height_px, options)?;
    Ok(canvas)
}
#[cfg(test)]
pub(crate) fn robust_quantile_dimension(values: impl Iterator<Item = usize>) -> usize {
    let mut values = values.collect::<Vec<_>>();
    values.sort_unstable();
    let rank = values.len().saturating_mul(9).div_ceil(10).max(1);
    values[rank - 1]
}
pub(crate) fn resample_bilevel(source: &GrayImage, width: usize, height: usize) -> GrayImage {
    let mut resampled = source.resample_to_dimensions(width, height);
    resampled
        .data_mut()
        .par_iter_mut()
        .for_each(|value| *value = if *value < 128 { 0 } else { 255 });
    resampled
}
#[cfg(test)]
pub(crate) fn optical_content_bounds_x(raster: &CleanupRaster) -> Option<(f64, f64)> {
    raster.bilevel().and_then(optical_binary_bounds_x)
}
#[cfg(test)]
pub(crate) fn optical_content_center_x(raster: &CleanupRaster) -> Option<f64> {
    optical_content_bounds_x(raster).map(|(left, right)| (left + right) * 0.5)
}
pub(crate) fn optical_binary_bounds_x(binary: &BinaryImage) -> Option<(f64, f64)> {
    let width = binary.width();
    let wpl = binary.words_per_line();
    let words = binary.words();
    let mut columns = vec![0usize; width];
    let mut ink = 0usize;
    for y in 0..binary.height() {
        let row_words = &words[y * wpl..(y + 1) * wpl];
        for (wi, &word) in row_words.iter().enumerate() {
            if word == 0 {
                continue;
            }
            let base = wi * 32;
            let mut w = word;
            while w != 0 {
                let bit = w.leading_zeros() as usize;
                let x = base + bit;
                if x >= width {
                    break;
                }
                columns[x] += 1;
                ink += 1;
                w &= !(1u32 << (31 - bit));
            }
        }
    }
    if ink == 0 {
        return None;
    }
    let lower_rank = ((ink - 1) as f64 * 0.01).floor() as usize;
    let upper_rank = ((ink - 1) as f64 * 0.99).ceil() as usize;
    let percentile_column = |rank: usize| {
        let mut cumulative = 0usize;
        columns.iter().position(|count| {
            cumulative += *count;
            cumulative > rank
        })
    };
    let left = percentile_column(lower_rank)?;
    let right = percentile_column(upper_rank)?;
    (left <= right).then_some((left as f64, right as f64 + 1.0))
}
pub(crate) fn gray_content_bounds_y(gray: &GrayImage) -> Option<(f64, f64)> {
    // The cleaned raster sits on a white canvas, so anything meaningfully
    // below paper is content - a pale photo sky included. An ink-dark
    // threshold here anchored photo leaves to their first *dark* region
    // instead of their visual top, misaligning facing plates. A small
    // per-row count guards against a stray dust pixel defining the bound.
    const CONTENT_BELOW_PAPER: u8 = 245;
    const MINIMUM_ROW_PIXELS: usize = 3;
    let mut first = None;
    let mut last = None;
    for y in 0..gray.height() {
        let mut row_pixels = 0usize;
        for x in 0..gray.width() {
            if gray.get(x, y) < CONTENT_BELOW_PAPER {
                row_pixels += 1;
                if row_pixels >= MINIMUM_ROW_PIXELS {
                    break;
                }
            }
        }
        if row_pixels >= MINIMUM_ROW_PIXELS {
            first.get_or_insert(y);
            last = Some(y);
        }
    }
    Some((first? as f64, last? as f64 + 1.0))
}
pub(crate) fn align_spread_vertical_placements(
    placements: &mut [Option<(CanvasPlacement, DocumentCanvas)>],
    intrinsic_heights: &[usize],
    content_tops: &[Option<f64>],
    proven_top_paper: &[usize],
    canvas: &DocumentCanvas,
) {
    if placements.len() != 2
        || intrinsic_heights.len() != placements.len()
        || content_tops.len() != placements.len()
        || proven_top_paper.len() != placements.len()
    {
        return;
    }
    let [Some((first, _)), Some((second, _))] = placements else {
        return;
    };
    // A leaf placed against the caller's ink anchor already answers the spread
    // question across the whole document. Re-anchoring the pair here would
    // overwrite that answer with a two-page one.
    if first.ink_aligned || second.ink_aligned {
        return;
    }
    let Some(first_content_top) = content_tops[0] else {
        return;
    };
    let Some(second_content_top) = content_tops[1] else {
        return;
    };
    if !first_content_top.is_finite() || !second_content_top.is_finite() {
        return;
    }
    let first_scale = first.content_height as f64 / intrinsic_heights[0].max(1) as f64;
    let second_scale = second.content_height as f64 / intrinsic_heights[1].max(1) as f64;
    let first_scaled_top = first_content_top * first_scale;
    let second_scaled_top = second_content_top * second_scale;
    // The union's top is the later of the two local anchors: this reserves
    // enough headroom for both leaves' first meaningful content row without
    // allowing a leaf with a shorter crop to start visibly lower.
    let current_target =
        (first.top as f64 + first_scaled_top).max(second.top as f64 + second_scaled_top);
    // A spread may need to trim crop headroom above a leaf's effective origin
    // to reach the shared content anchor when one leaf already occupies the
    // full margin box. Only rows proven to be paper in every plane may go,
    // less one row for the support of the resampling filter; a leaf that runs
    // out of them stops short of the anchor. The materializer records the
    // trimmed rows.
    let trimmable = |proven: usize, scale: f64| ((proven as f64 * scale).floor() - 1.0).max(0.0);
    let first_max_top = canvas
        .height_px
        .saturating_sub(first.requested_margins[3])
        .saturating_sub(first.content_height) as f64;
    let second_max_top = canvas
        .height_px
        .saturating_sub(second.requested_margins[3])
        .saturating_sub(second.content_height) as f64;
    let shared_max = (first_max_top + first_scaled_top).min(second_max_top + second_scaled_top);
    let target = current_target.min(shared_max);
    let set_effective_top =
        |placement: &mut CanvasPlacement, desired: f64, max_top: f64, trimmable: f64| {
            let effective_top =
                (desired.round() as isize).clamp(-(trimmable as isize), max_top as isize);
            if effective_top < 0 {
                placement.top = 0;
                placement.intrinsic_overflow_top = (-effective_top) as usize;
            } else {
                placement.top = effective_top as usize;
                placement.intrinsic_overflow_top = 0;
            }
        };
    set_effective_top(
        first,
        target - first_scaled_top,
        first_max_top,
        trimmable(proven_top_paper[0], first_scale),
    );
    set_effective_top(
        second,
        target - second_scaled_top,
        second_max_top,
        trimmable(proven_top_paper[1], second_scale),
    );
}
#[cfg(test)]
pub(crate) fn place_on_white_canvas(
    source: &GrayImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
) -> GrayImage {
    place_on_white_canvas_with_source_offset(source, width, height, left, top, 0)
}
#[cfg(test)]
pub(crate) fn place_on_white_canvas_with_source_offset(
    source: &GrayImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    source_offset_x: usize,
) -> GrayImage {
    place_on_white_canvas_with_source_offsets(source, width, height, left, top, source_offset_x, 0)
}
#[cfg(test)]
pub(crate) fn place_on_white_canvas_with_source_offsets(
    source: &GrayImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    source_offset_x: usize,
    source_offset_y: usize,
) -> GrayImage {
    place_on_white_canvas_with_source_window(
        source,
        width,
        height,
        left,
        top,
        source_offset_x,
        0,
        source_offset_y,
    )
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_on_white_canvas_with_source_window(
    source: &GrayImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    source_offset_x: usize,
    source_offset_right: usize,
    source_offset_y: usize,
) -> GrayImage {
    place_on_gray_canvas_with_source_window(
        source,
        width,
        height,
        left,
        top,
        255,
        source_offset_x,
        source_offset_y,
        source_offset_right,
    )
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_on_gray_canvas_with_source_window(
    source: &GrayImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    fill: u8,
    source_offset_x: usize,
    source_offset_y: usize,
    source_offset_right: usize,
) -> GrayImage {
    assert!(
        left < width || source.width() == 0,
        "canvas placement offset {left} is outside width {width}"
    );
    assert!(
        top < height || source.height() == 0,
        "canvas placement offset {top} is outside height {height}"
    );
    assert!(
        source_offset_x <= source.width(),
        "canvas source offset {source_offset_x} is outside source width {}",
        source.width()
    );
    assert!(
        source_offset_y <= source.height(),
        "canvas source offset {source_offset_y} is outside source height {}",
        source.height()
    );
    assert!(
        source_offset_x.saturating_add(source_offset_right) <= source.width(),
        "canvas source window {source_offset_x}..-{} is outside source width {}",
        source_offset_right,
        source.width()
    );
    let mut canvas = GrayImage::new(width, height, fill);
    canvas
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            if let Some(source_y) = y
                .checked_sub(top)
                .and_then(|y| y.checked_add(source_offset_y))
                .filter(|&y| y < source.height())
            {
                let copy_width = width.saturating_sub(left).min(
                    source
                        .width()
                        .saturating_sub(source_offset_x)
                        .saturating_sub(source_offset_right),
                );
                if copy_width > 0 {
                    row[left..left + copy_width].copy_from_slice(
                        &source.row(source_y)[source_offset_x..source_offset_x + copy_width],
                    );
                }
            }
        });
    canvas
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn place_rgb_on_white_canvas_with_source_window(
    source: &RgbImage,
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    source_offset_x: usize,
    source_offset_right: usize,
    source_offset_y: usize,
) -> RgbImage {
    assert!(
        left < width || source.width() == 0,
        "canvas placement offset {left} is outside width {width}"
    );
    assert!(
        top < height || source.height() == 0,
        "canvas placement offset {top} is outside height {height}"
    );
    assert!(
        source_offset_x <= source.width(),
        "canvas source offset {source_offset_x} is outside source width {}",
        source.width()
    );
    assert!(
        source_offset_y <= source.height(),
        "canvas source offset {source_offset_y} is outside source height {}",
        source.height()
    );
    assert!(
        source_offset_x.saturating_add(source_offset_right) <= source.width(),
        "canvas source window {source_offset_x}..-{} is outside source width {}",
        source_offset_right,
        source.width()
    );
    let mut canvas = RgbImage::new(width, height, [255; 3]);
    canvas
        .data_mut()
        .par_chunks_mut(width * 3)
        .enumerate()
        .for_each(|(y, row)| {
            if let Some(source_y) = y
                .checked_sub(top)
                .and_then(|y| y.checked_add(source_offset_y))
                .filter(|&y| y < source.height())
            {
                let copy_width = width.saturating_sub(left).min(
                    source
                        .width()
                        .saturating_sub(source_offset_x)
                        .saturating_sub(source_offset_right),
                );
                if copy_width > 0 {
                    let start = left * 3;
                    row[start..start + copy_width * 3].copy_from_slice(
                        &source.row(source_y)
                            [source_offset_x * 3..(source_offset_x + copy_width) * 3],
                    );
                }
            }
        });
    canvas
}

pub(crate) fn geometry_output_from_cleanup_result(
    output: &CleanupResult,
    options: &CleanupOptions,
) -> GeometryOutput {
    let (paper_width, paper_height) = matched_output_paper_dimensions_for(
        output.metadata.input_width,
        output.metadata.input_height,
        output.metadata.rotation,
        output.metadata.half,
    );
    let (fold_side_near_paper_run, outer_near_paper_edge_runs) = paper_edge_runs_for_output(output);
    let content_detected = output.metadata.content_box.is_some();
    let spread_content_top = spread_content_top_for_output(output);
    let top_paper_rows = if options.match_page_size
        && !options.ocr_mode
        && content_detected
        && spread_content_top.is_some()
    {
        top_paper_rows_for_output(output)
    } else {
        0
    };
    GeometryOutput::from_parts(GeometryOutputParts {
        options: options.clone(),
        source_page_index: output.metadata.source_page_index,
        half: output.metadata.half,
        width: output.image.width(),
        height: output.image.height(),
        paper_width,
        paper_height,
        content_detected,
        spread_content_top,
        top_paper_rows,
        optical_content_bounds_x: content_detected
            .then(|| optical_content_bounds_x_for_output(output))
            .flatten(),
        fold_side_near_paper_run,
        outer_near_paper_edge_runs,
        ink_anchor_x: intrinsic_ink_anchor(
            options,
            output.metadata.half,
            output.metadata.ink_landmark_intrinsic_x,
        ),
    })
}

fn geometry_plane_view(
    output: &CleanupResult,
) -> crate::engine::output_geometry::GeometryPlaneView<'_> {
    use crate::engine::output_geometry::{
        GeometryMixedLayersView, GeometryPlaneView, GeometryRasterView,
    };
    GeometryPlaneView {
        image: match &output.image {
            CleanupRaster::Gray(image) => GeometryRasterView::Gray(image),
            CleanupRaster::Bilevel(image) => GeometryRasterView::Bilevel(image),
        },
        color_image: output.color_image.as_ref(),
        picture_mask: output.picture_mask.as_ref(),
        tone_preservation_alpha: output.tone_preservation_alpha.as_ref(),
        mixed_layers: output
            .mixed_layers
            .as_ref()
            .map(|layers| GeometryMixedLayersView {
                foreground_mask: &layers.foreground_mask,
                foreground_alpha: layers.foreground_alpha.as_ref(),
                background: &layers.background,
                color_background: layers.color_background.as_ref(),
            }),
        output_mode: output.metadata.output_mode,
        half: output.metadata.half,
        fallback_content_top: output
            .metadata
            .content_box
            .map(|content| content.y - output.metadata.crop_rect.y)
            .filter(|top| top.is_finite() && *top >= 0.0),
    }
}

fn apply_geometry_raster(
    output: &mut CleanupResult,
    image: crate::engine::output_geometry::GeometryRaster,
) {
    use crate::engine::output_geometry::GeometryRaster;
    output.image = match image {
        GeometryRaster::Gray(image) => CleanupRaster::Gray(image),
        GeometryRaster::Bilevel(image) => CleanupRaster::Bilevel(image),
    };
}

fn take_geometry_raster(
    output: &mut CleanupResult,
) -> crate::engine::output_geometry::GeometryRaster {
    match std::mem::replace(
        &mut output.image,
        CleanupRaster::Gray(GrayImage::new(1, 1, 255)),
    ) {
        CleanupRaster::Gray(image) => crate::engine::output_geometry::GeometryRaster::Gray(image),
        CleanupRaster::Bilevel(image) => {
            crate::engine::output_geometry::GeometryRaster::Bilevel(image)
        }
    }
}

fn take_geometry_layers(
    output: &mut CleanupResult,
) -> Option<crate::engine::output_geometry::GeometryMixedLayers> {
    output.mixed_layers.take().map(
        |layers| crate::engine::output_geometry::GeometryMixedLayers {
            foreground_mask: layers.foreground_mask,
            foreground_alpha: layers.foreground_alpha,
            background: layers.background,
            color_background: layers.color_background,
            source_mrc: layers.source_mrc,
        },
    )
}

fn restore_geometry_layers(
    output: &mut CleanupResult,
    layers: Option<crate::engine::output_geometry::GeometryMixedLayers>,
) {
    output.mixed_layers = layers.map(|layers| crate::engine::render::MixedLayers {
        foreground_mask: layers.foreground_mask,
        foreground_alpha: layers.foreground_alpha,
        background: layers.background,
        color_background: layers.color_background,
        source_mrc: layers.source_mrc,
    });
}

pub(crate) fn match_primary_raster_in_memory(
    output: &mut CleanupResult,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) {
    let intrinsic_width = output.image.width();
    let intrinsic_height = output.image.height();
    let image = take_geometry_raster(output);
    let color_image = output.color_image.take();
    let (image, color_image) = crate::engine::output_geometry::compose_primary_raster(
        image,
        color_image,
        placement,
        canvas,
    );
    apply_geometry_raster(output, image);
    output.color_image = color_image;
    output.metadata.intrinsic_raster_width = Some(intrinsic_width);
    output.metadata.intrinsic_raster_height = Some(intrinsic_height);
    output.metadata.output_width = placement.content_width;
    output.metadata.output_height = placement.content_height;
    output.metadata.pdf_image_placement = None;
}

pub(crate) fn match_picture_mask_in_memory(
    output: &mut CleanupResult,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) {
    output.picture_mask = crate::engine::output_geometry::compose_picture_mask(
        output.picture_mask.take(),
        placement,
        canvas,
    );
}

pub(crate) fn match_tone_preservation_alpha_in_memory(
    output: &mut CleanupResult,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) {
    output.tone_preservation_alpha =
        crate::engine::output_geometry::compose_tone_preservation_alpha(
            output.tone_preservation_alpha.take(),
            placement,
            canvas,
        );
}

pub(crate) fn restore_mixed_composite_from_layers(output: &mut CleanupResult) {
    let layers = output.mixed_layers.as_ref().map(|layers| {
        crate::engine::output_geometry::GeometryMixedLayersView {
            foreground_mask: &layers.foreground_mask,
            foreground_alpha: layers.foreground_alpha.as_ref(),
            background: &layers.background,
            color_background: layers.color_background.as_ref(),
        }
    });
    if let Some((image, color_image)) =
        crate::engine::output_geometry::restore_mixed_composite(layers)
    {
        apply_geometry_raster(output, image);
        output.color_image = color_image;
    }
}

pub(crate) fn match_layers_in_memory(
    output: &mut CleanupResult,
    options: &CleanupOptions,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) {
    let layers = take_geometry_layers(output);
    let picture_mask = output.picture_mask.as_ref();
    let layers = crate::engine::output_geometry::compose_layers(
        picture_mask,
        layers,
        options,
        placement,
        canvas,
    );
    restore_geometry_layers(output, layers);
}

pub(crate) fn paper_edge_runs_for_output(output: &CleanupResult) -> (usize, NearPaperEdgeRuns) {
    let planes = geometry_plane_view(output);
    crate::engine::output_geometry::paper_edge_runs(&planes)
}

pub(crate) fn optical_content_bounds_x_for_output(output: &CleanupResult) -> Option<(f64, f64)> {
    let planes = geometry_plane_view(output);
    crate::engine::output_geometry::planes_optical_content_bounds_x(&planes)
}

pub(crate) fn spread_content_top_for_output(output: &CleanupResult) -> Option<f64> {
    let planes = geometry_plane_view(output);
    crate::engine::output_geometry::spread_content_top(&planes)
}

/// Only the two leaves of a spread are aligned to each other, so a full page
/// has no rows to prove.
pub(crate) fn top_paper_rows_for_output(output: &CleanupResult) -> usize {
    if output.metadata.half == PageHalf::Full {
        return 0;
    }
    let planes = geometry_plane_view(output);
    crate::engine::output_geometry::top_paper_rows(&planes)
}

pub(crate) fn apply_canvas_metadata(
    metadata: &mut CleanupMetadata,
    placement: CanvasPlacement,
    canvas: &DocumentCanvas,
) {
    let facts = crate::engine::output_geometry::canvas_metadata_facts(placement, canvas);
    metadata.soft_margins_pixels = facts.soft_margins_pixels;
    metadata.applied_margins = placement
        .requested_margins
        .map(|margin| margin as f64)
        .into();
    metadata.uniform_canvas = true;
    metadata.canvas_policy = MatchedCanvasPolicy::StrictMaximum;
    metadata.canvas_overflow = facts.canvas_overflow;
    metadata.matched_canvas_target_width = Some(canvas.width_px);
    metadata.matched_canvas_target_height = Some(canvas.height_px);
    metadata.matched_canvas_target_width_points = Some(canvas.width_points);
    metadata.matched_canvas_target_height_points = Some(canvas.height_points);
    metadata.matched_canvas_content_width = Some(placement.content_width);
    metadata.matched_canvas_content_height = Some(placement.content_height);
    metadata.matched_canvas_optical_placement = placement.optical_content_centered;
    metadata.matched_canvas_optical_content_left =
        placement.optical_content_bounds_x.map(|(left, _)| left);
    metadata.matched_canvas_optical_content_right =
        placement.optical_content_bounds_x.map(|(_, right)| right);
    metadata.matched_canvas_intrinsic_overflow_left = placement.intrinsic_overflow_left;
    metadata.matched_canvas_intrinsic_overflow_right = placement.intrinsic_overflow_right;
    metadata.matched_canvas_intrinsic_overflow_top = placement.intrinsic_overflow_top;
    metadata.fold_clip_left = placement.fold_clip_left;
    metadata.fold_clip_right = placement.fold_clip_right;
    metadata.canvas_width = canvas.width_px;
    metadata.canvas_height = canvas.height_px;
    metadata.placement_offset_x = placement.left;
    metadata.placement_offset_y = placement.top;
    metadata.warning_events.extend(
        canvas_placement_warning_events(placement, canvas, metadata.content_box.is_some())
            .into_iter()
            .map(canvas_warning_to_protocol),
    );
}

pub(crate) fn canvas_warning_to_protocol(
    warning: crate::engine::output_geometry::CanvasWarning,
) -> CleanupWarningEvent {
    use crate::engine::output_geometry::CanvasWarning;
    match warning {
        CanvasWarning::MatchedCanvasContentFitted {
            content_width,
            content_height,
            inner_width,
            inner_height,
            document_canvas_width,
            document_canvas_height,
            scale_percent_tenths,
        } => CleanupWarningEvent::MatchedCanvasContentFitted {
            unit: WarningExtentUnit::Px,
            content_width,
            content_height,
            inner_width,
            inner_height,
            document_canvas_width,
            document_canvas_height,
            scale_percent_tenths,
        },
        CanvasWarning::MatchedCanvasMarginsReduced => {
            CleanupWarningEvent::MatchedCanvasMarginsReduced
        }
        CanvasWarning::MatchedCanvasMarginsUnavailable => {
            CleanupWarningEvent::MatchedCanvasMarginsUnavailable
        }
        CanvasWarning::MatchedCanvasPaperDownscaled {
            paper_scale,
            document_canvas_width,
            document_canvas_height,
            paper_width,
            paper_height,
            ..
        } => CleanupWarningEvent::MatchedCanvasPaperDownscaled {
            unit: WarningExtentUnit::Px,
            scale_percent_tenths: crate::engine::render::fitted_percent_tenths(paper_scale),
            document_canvas_width,
            document_canvas_height,
            paper_width,
            paper_height,
        },
        CanvasWarning::MatchedCanvasOpticalCenteringFallback => {
            CleanupWarningEvent::MatchedCanvasOpticalCenteringFallback
        }
        CanvasWarning::MatchedCanvasIntrinsicOverflow { left_px, right_px } => {
            CleanupWarningEvent::MatchedCanvasIntrinsicOverflow { left_px, right_px }
        }
        CanvasWarning::MatchedCanvasSpreadHeadroomTrimmed { top_px } => {
            CleanupWarningEvent::MatchedCanvasSpreadHeadroomTrimmed { top_px }
        }
        CanvasWarning::MatchedCanvasFoldColumnsDiscarded {
            left_columns,
            right_columns,
        } => CleanupWarningEvent::MatchedCanvasFoldColumnsDiscarded {
            left_columns,
            right_columns,
        },
    }
}

pub(crate) fn aspect_ratio_matches(
    input_width: usize,
    input_height: usize,
    reference_width: usize,
    reference_height: usize,
) -> bool {
    let input_aspect = input_width as f64 / input_height.max(1) as f64;
    let reference_aspect = reference_width as f64 / reference_height.max(1) as f64;
    !matches!(
        (input_aspect / reference_aspect - 1.0)
            .abs()
            .partial_cmp(&0.02),
        Some(std::cmp::Ordering::Greater)
    )
}

#[cfg(test)]
#[path = "output_geometry_tests.rs"]
mod tests;

#[cfg(test)]
mod binary_placement_parity_tests {
    use super::*;

    #[test]
    fn direct_1to1_binary_canvas_placement_matches_gray_roundtrip() {
        for (src_w, src_h, canvas_w, canvas_h, left, top, off_l, off_r, off_y) in [
            (32, 16, 64, 32, 0, 0, 0, 0, 0),
            (33, 19, 80, 40, 7, 5, 3, 2, 1),
            (65, 25, 96, 48, 31, 9, 17, 11, 4),
            (137, 41, 128, 35, 13, 3, 29, 19, 7),
            (5, 7, 64, 20, 30, 2, 1, 1, 0),
            (96, 12, 96, 12, 0, 0, 0, 0, 0),
        ] {
            let mut src = BinaryImage::new(src_w, src_h);
            for y in 0..src_h {
                for x in 0..src_w {
                    if (x * 13 + y * 29 + x * y) % 5 < 2 {
                        src.set(x, y, true);
                    }
                }
            }
            let direct = place_binary_on_canvas_with_source_window(
                &src, canvas_w, canvas_h, left, top, off_l, off_r, off_y,
            );
            let gray = binary_to_gray(&src);
            let placed_gray = place_on_white_canvas_with_source_window(
                &gray, canvas_w, canvas_h, left, top, off_l, off_r, off_y,
            );
            let reference = BinaryImage::from_fn_parallel(canvas_w, canvas_h, |x, y| {
                placed_gray.get(x, y) < 128
            });
            assert_eq!(
                direct, reference,
                "mismatch for src={src_w}x{src_h} canvas={canvas_w}x{canvas_h} left={left} top={top} off=({off_l},{off_r},{off_y})"
            );
        }
    }
}
