use crate::{io::png::RgbImage, DewarpOptions};
use scan_primitives::parallel::{self, prelude::*};
use scan_primitives::{GrayImage, Point, Projective};
use std::sync::{Arc, OnceLock};
use thiserror::Error;

pub const DEWARP_GRID_SIZE: usize = 17;
const MIN_CURVE_SEPARATION: f64 = 0.05;
const MIN_ENDPOINT_CROSS_RATIO: f64 = 0.01;
const MAX_JACOBIAN_RATIO: f64 = 20.0;

#[derive(Clone, Debug, Error, PartialEq)]
pub enum DewarpModelError {
    #[error("dewarp-model-insufficient-points: each directrix requires at least two points")]
    InsufficientPoints,
    #[error("dewarp-model-invalid-depth: depth must be finite and between -0.9 and 4.0")]
    InvalidDepth,
    #[error("dewarp-model-endpoint-order: endpoint quadrilateral must be convex TL/TR/BR/BL with consistent orientation")]
    EndpointOrder,
    #[error("dewarp-model-degenerate-endpoints: endpoint quadrilateral is degenerate")]
    DegenerateEndpoints,
    #[error("dewarp-model-noninvertible-homography: endpoint homography is not invertible")]
    NoninvertibleHomography,
    #[error("dewarp-model-invalid-point: {directrix} directrix contains a point that cannot be normalized")]
    InvalidPoint { directrix: &'static str },
    #[error("dewarp-model-zero-length: {directrix} directrix has zero length")]
    ZeroLength { directrix: &'static str },
    #[error("dewarp-model-nonmonotonic-x: {directrix} directrix does not progress monotonically in normalized x")]
    NonMonotonicX { directrix: &'static str },
    #[error(
        "dewarp-model-curve-separation: directrices cross or fall below 5% vertical separation"
    )]
    CurveSeparation,
    #[error("dewarp-model-nonpositive-jacobian: mapping folds or reverses orientation on the 17x17 validity grid")]
    NonPositiveJacobian,
    #[error("dewarp-model-excessive-magnification: Jacobian magnitude ratio exceeds 20x on the 17x17 validity grid")]
    ExcessiveMagnification,
}

#[derive(Clone, Debug)]
pub struct DewarpModel {
    homography: Projective,
    inverse_homography: Projective,
    top: ArcPolyline,
    bottom: ArcPolyline,
    depth: f64,
    approx_stations: Arc<OnceLock<Box<[DirectrixStation]>>>,
}

#[derive(Clone, Copy, Debug)]
struct DirectrixStation {
    u: f64,
    top_x: f64,
    top_y: f64,
    dx: f64,
    dy: f64,
    length2: f64,
}

#[derive(Clone, Debug)]
struct ArcPolyline {
    points: Vec<Point>,
    cumulative: Vec<f64>,
    length: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct DewarpCoordinateTable {
    top_pts: Vec<Option<Point>>,
    bottom_pts: Vec<Option<Point>>,
    proj_v: Vec<Option<f64>>,
    inverse_homography: Projective,
}

impl DewarpCoordinateTable {
    #[inline]
    pub(crate) fn map_corner(&self, x: usize, y: usize) -> Option<Point> {
        let top = self.top_pts[x]?;
        let bottom = self.bottom_pts[x]?;
        let projected_v = self.proj_v[y]?;
        let normalized = Point::new(
            top.x + (bottom.x - top.x) * projected_v,
            top.y + (bottom.y - top.y) * projected_v,
        );
        self.inverse_homography.apply(normalized)
    }
}

impl DewarpModel {
    pub(crate) fn precompute_table<FU, FV>(
        &self,
        width: usize,
        height: usize,
        u_at: FU,
        v_at: FV,
    ) -> DewarpCoordinateTable
    where
        FU: Fn(usize) -> Option<f64>,
        FV: Fn(usize) -> Option<f64>,
    {
        let mut top_pts = Vec::with_capacity(width.saturating_add(1));
        let mut bottom_pts = Vec::with_capacity(width.saturating_add(1));
        for x in 0..=width {
            if let Some(u) = u_at(x) {
                let clamped = u.clamp(0.0, 1.0);
                top_pts.push(Some(self.top.sample(clamped)));
                bottom_pts.push(Some(self.bottom.sample(clamped)));
            } else {
                top_pts.push(None);
                bottom_pts.push(None);
            }
        }
        let mut proj_v = Vec::with_capacity(height.saturating_add(1));
        for y in 0..=height {
            let projected = v_at(y).and_then(|v| {
                let denominator = 1.0 + self.depth * (1.0 - v);
                if denominator.abs() < 1e-9 {
                    None
                } else {
                    Some((v / denominator).clamp(0.0, 1.0))
                }
            });
            proj_v.push(projected);
        }
        DewarpCoordinateTable {
            top_pts,
            bottom_pts,
            proj_v,
            inverse_homography: self.inverse_homography,
        }
    }

    pub fn from_options(options: &DewarpOptions) -> Result<Self, DewarpModelError> {
        if options.top_curve.len() < 2 || options.bottom_curve.len() < 2 {
            return Err(DewarpModelError::InsufficientPoints);
        }
        if !options.depth.is_finite() || !(-0.9..=4.0).contains(&options.depth) {
            return Err(DewarpModelError::InvalidDepth);
        }
        let corners = [
            options.top_curve[0],
            *options.top_curve.last().unwrap(),
            *options.bottom_curve.last().unwrap(),
            options.bottom_curve[0],
        ];
        validate_endpoint_order(corners)?;
        let unit = [
            Point::new(0.0, 0.0),
            Point::new(1.0, 0.0),
            Point::new(1.0, 1.0),
            Point::new(0.0, 1.0),
        ];
        let homography =
            homography_from_four(corners, unit).ok_or(DewarpModelError::DegenerateEndpoints)?;
        let inverse_homography = homography
            .inverse()
            .ok_or(DewarpModelError::NoninvertibleHomography)?;
        let top_points = options
            .top_curve
            .iter()
            .map(|&point| {
                homography
                    .apply(point)
                    .ok_or(DewarpModelError::InvalidPoint { directrix: "top" })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let bottom_points = options
            .bottom_curve
            .iter()
            .map(|&point| {
                homography
                    .apply(point)
                    .ok_or(DewarpModelError::InvalidPoint {
                        directrix: "bottom",
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        validate_monotonic_x(&top_points, "top")?;
        validate_monotonic_x(&bottom_points, "bottom")?;
        validate_curve_separation(&top_points, &bottom_points)?;
        let model = Self {
            homography,
            inverse_homography,
            top: ArcPolyline::new(top_points, "top")?,
            bottom: ArcPolyline::new(bottom_points, "bottom")?,
            depth: options.depth,
            approx_stations: Arc::new(OnceLock::new()),
        };
        model.validate_jacobian()?;
        Ok(model)
    }

    pub fn map_unit_to_source(&self, u: f64, v: f64) -> Option<Point> {
        let top = self.top.sample(u.clamp(0.0, 1.0));
        let bottom = self.bottom.sample(u.clamp(0.0, 1.0));
        let denominator = 1.0 + self.depth * (1.0 - v);
        if denominator.abs() < 1e-9 {
            return None;
        }
        let projected_v = (v / denominator).clamp(0.0, 1.0);
        let normalized = Point::new(
            top.x + (bottom.x - top.x) * projected_v,
            top.y + (bottom.y - top.y) * projected_v,
        );
        self.inverse_homography.apply(normalized)
    }

    pub fn map_source_to_unit_approx(&self, source: Point) -> Option<Point> {
        let normalized = self.homography.apply(source)?;
        let stations = self.approx_stations.get_or_init(|| {
            let mut stations = Vec::with_capacity(257);
            for step in 0..=256 {
                let u = step as f64 / 256.0;
                let top = self.top.sample(u);
                let bottom = self.bottom.sample(u);
                let dx = bottom.x - top.x;
                let dy = bottom.y - top.y;
                let length2 = dx * dx + dy * dy;
                if length2 <= 1e-12 {
                    continue;
                }
                stations.push(DirectrixStation {
                    u,
                    top_x: top.x,
                    top_y: top.y,
                    dx,
                    dy,
                    length2,
                });
            }
            stations.into_boxed_slice()
        });
        let mut best_u = 0.0;
        let mut best_projected = 0.0;
        let mut best_distance = f64::INFINITY;
        let mut found = false;
        for station in stations.iter() {
            let projected = ((normalized.x - station.top_x) * station.dx
                + (normalized.y - station.top_y) * station.dy)
                / station.length2;
            let px = station.top_x + station.dx * projected;
            let py = station.top_y + station.dy * projected;
            let distance = (px - normalized.x).powi(2) + (py - normalized.y).powi(2);
            if distance < best_distance {
                best_u = station.u;
                best_projected = projected;
                best_distance = distance;
                found = true;
            }
        }
        if !found {
            return Some(Point::new(0.0, 0.0));
        }
        let p = best_projected.clamp(0.0, 1.0);
        let v = p * (1.0 + self.depth) / (1.0 + p * self.depth);
        Some(Point::new(best_u, v))
    }

    /// Counts non-positive or non-finite samples on the same 17x17 Jacobian
    /// grid used by C2 model validation. Validated models necessarily return
    /// zero; the harness keeps this explicit counter as a catastrophic-warp
    /// regression metric.
    pub fn sampled_jacobian_failures(&self) -> usize {
        let mut failures = 0;
        for row in 0..DEWARP_GRID_SIZE {
            for column in 0..DEWARP_GRID_SIZE {
                let u = column as f64 / (DEWARP_GRID_SIZE - 1) as f64;
                let v = row as f64 / (DEWARP_GRID_SIZE - 1) as f64;
                if numerical_jacobian(self, u, v)
                    .is_none_or(|value| !value.is_finite() || value <= 1e-12)
                {
                    failures += 1;
                }
            }
        }
        failures
    }

    fn validate_jacobian(&self) -> Result<(), DewarpModelError> {
        let mut minimum = f64::INFINITY;
        let mut maximum: f64 = 0.0;
        for row in 0..DEWARP_GRID_SIZE {
            for column in 0..DEWARP_GRID_SIZE {
                let u = column as f64 / (DEWARP_GRID_SIZE - 1) as f64;
                let v = row as f64 / (DEWARP_GRID_SIZE - 1) as f64;
                let determinant = numerical_jacobian(self, u, v)
                    .filter(|value| value.is_finite() && *value > 1e-12)
                    .ok_or(DewarpModelError::NonPositiveJacobian)?;
                minimum = minimum.min(determinant);
                maximum = maximum.max(determinant);
            }
        }
        if maximum / minimum > MAX_JACOBIAN_RATIO {
            return Err(DewarpModelError::ExcessiveMagnification);
        }
        Ok(())
    }
}

impl ArcPolyline {
    fn new(points: Vec<Point>, directrix: &'static str) -> Result<Self, DewarpModelError> {
        let mut cumulative = vec![0.0];
        for pair in points.windows(2) {
            let length = ((pair[1].x - pair[0].x).powi(2) + (pair[1].y - pair[0].y).powi(2)).sqrt();
            cumulative.push(cumulative.last().copied().unwrap() + length);
        }
        let length = *cumulative.last().unwrap();
        if length <= 1e-9 {
            return Err(DewarpModelError::ZeroLength { directrix });
        }
        Ok(Self {
            points,
            cumulative,
            length,
        })
    }
    fn sample(&self, position: f64) -> Point {
        let target = position * self.length;
        let segment = self
            .cumulative
            .partition_point(|&distance| distance < target)
            .clamp(1, self.points.len() - 1)
            - 1;
        let start = self.cumulative[segment];
        let end = self.cumulative[segment + 1];
        let amount = if end > start {
            (target - start) / (end - start)
        } else {
            0.0
        };
        Point::new(
            self.points[segment].x + (self.points[segment + 1].x - self.points[segment].x) * amount,
            self.points[segment].y + (self.points[segment + 1].y - self.points[segment].y) * amount,
        )
    }
}

fn validate_endpoint_order(corners: [Point; 4]) -> Result<(), DewarpModelError> {
    let crosses = std::array::from_fn::<_, 4, _>(|index| {
        let a = corners[index];
        let b = corners[(index + 1) % corners.len()];
        let c = corners[(index + 2) % corners.len()];
        (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x)
    });
    let minimum = crosses
        .iter()
        .map(|value| value.abs())
        .fold(f64::INFINITY, f64::min);
    let maximum = crosses.iter().map(|value| value.abs()).fold(0.0, f64::max);
    if crosses
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
        || maximum <= 1e-12
        || minimum / maximum < MIN_ENDPOINT_CROSS_RATIO
    {
        return Err(DewarpModelError::EndpointOrder);
    }
    Ok(())
}

fn validate_monotonic_x(points: &[Point], directrix: &'static str) -> Result<(), DewarpModelError> {
    if points.windows(2).any(|pair| pair[1].x - pair[0].x <= 1e-9) {
        return Err(DewarpModelError::NonMonotonicX { directrix });
    }
    Ok(())
}

fn validate_curve_separation(top: &[Point], bottom: &[Point]) -> Result<(), DewarpModelError> {
    // Both curves are piecewise linear and monotonic in x, so their vertical
    // separation is linear between the union of their x breakpoints. Checking
    // every breakpoint proves the minimum over the full width, rather than
    // relying on a sampling interval that could miss a narrow crossing.
    let mut breakpoints = top
        .iter()
        .chain(bottom)
        .map(|point| point.x.clamp(0.0, 1.0))
        .collect::<Vec<_>>();
    breakpoints.push(0.0);
    breakpoints.push(1.0);
    breakpoints.sort_by(f64::total_cmp);
    breakpoints.dedup_by(|left, right| (*left - *right).abs() <= 1e-12);
    for x in breakpoints {
        let top_y = sample_polyline_at_x(top, x).ok_or(DewarpModelError::CurveSeparation)?;
        let bottom_y = sample_polyline_at_x(bottom, x).ok_or(DewarpModelError::CurveSeparation)?;
        if bottom_y - top_y < MIN_CURVE_SEPARATION {
            return Err(DewarpModelError::CurveSeparation);
        }
    }
    Ok(())
}

fn sample_polyline_at_x(points: &[Point], x: f64) -> Option<f64> {
    let first = *points.first()?;
    let last = *points.last()?;
    if x <= first.x {
        return Some(first.y);
    }
    if x >= last.x {
        return Some(last.y);
    }
    let pair = points.windows(2).find(|pair| pair[1].x >= x)?;
    let amount = (x - pair[0].x) / (pair[1].x - pair[0].x);
    Some(pair[0].y + (pair[1].y - pair[0].y) * amount)
}

fn numerical_jacobian(model: &DewarpModel, u: f64, v: f64) -> Option<f64> {
    const STEP: f64 = 1.0 / 4096.0;
    let u0 = (u - STEP).max(0.0);
    let u1 = (u + STEP).min(1.0);
    let v0 = (v - STEP).max(0.0);
    let v1 = (v + STEP).min(1.0);
    let left = model.map_unit_to_source(u0, v)?;
    let right = model.map_unit_to_source(u1, v)?;
    let top = model.map_unit_to_source(u, v0)?;
    let bottom = model.map_unit_to_source(u, v1)?;
    let du = u1 - u0;
    let dv = v1 - v0;
    if du <= 0.0 || dv <= 0.0 {
        return None;
    }
    let dx_du = (right.x - left.x) / du;
    let dy_du = (right.y - left.y) / du;
    let dx_dv = (bottom.x - top.x) / dv;
    let dy_dv = (bottom.y - top.y) / dv;
    Some(dx_du * dy_dv - dy_du * dx_dv)
}

pub fn rasterize_inverse_area(
    source: &GrayImage,
    model: &DewarpModel,
    width: usize,
    height: usize,
) -> GrayImage {
    if width == 0 || height == 0 {
        return GrayImage::new(width, height, 255);
    }
    let width_f64 = width as f64;
    let height_f64 = height as f64;
    let table = model.precompute_table(
        width,
        height,
        |x| Some(x as f64 / width_f64),
        |y| Some(y as f64 / height_f64),
    );
    rasterize_inverse_area_grid_with(source, width, height, |x, y| table.map_corner(x, y))
}

pub fn rasterize_inverse_area_with<F>(
    source: &GrayImage,
    width: usize,
    height: usize,
    output_to_source: F,
) -> GrayImage
where
    F: Fn(Point) -> Option<Point> + Sync,
{
    rasterize_inverse_area_grid_with(source, width, height, |x, y| {
        output_to_source(Point::new(x as f64, y as f64))
    })
}

pub fn rasterize_inverse_area_rgb_with<F>(
    source: &RgbImage,
    width: usize,
    height: usize,
    output_to_source: F,
) -> RgbImage
where
    F: Fn(Point) -> Option<Point> + Sync,
{
    rasterize_inverse_area_grid_rgb_with(source, width, height, |x, y| {
        output_to_source(Point::new(x as f64, y as f64))
    })
}

pub(crate) fn rasterize_inverse_area_with_fill<F>(
    source: &GrayImage,
    outside_fill: u8,
    width: usize,
    height: usize,
    output_to_source: F,
) -> GrayImage
where
    F: Fn(Point) -> Option<Point> + Sync,
{
    rasterize_gray_grid_with(source, outside_fill, width, height, |x, y| {
        output_to_source(Point::new(x as f64, y as f64))
    })
}

/// Rasterizes two same-sized grayscale planes (`source_a` with white=255 outside,
/// `source_b` with `b_outside_fill` outside) in one shared grid + quad-integration pass.
pub(crate) fn rasterize_inverse_area_grid_pair_with<F>(
    source_a: &GrayImage,
    source_b: &GrayImage,
    b_outside_fill: u8,
    width: usize,
    height: usize,
    map_corner: F,
) -> (GrayImage, GrayImage)
where
    F: Fn(usize, usize) -> Option<Point> + Sync,
{
    assert_eq!(
        (source_a.width(), source_a.height()),
        (source_b.width(), source_b.height())
    );
    let mut out_a = GrayImage::new(width, height, 255);
    let mut out_b = GrayImage::new(width, height, b_outside_fill);
    let pair = GrayPairSource {
        a: source_a,
        b: source_b,
        b_outside: b_outside_fill,
    };
    run_corner_batches(width, height, map_corner, |first_y, batch_rows, corners| {
        let start = first_y * width;
        let end = (first_y + batch_rows) * width;
        out_a.data_mut()[start..end]
            .par_chunks_mut(width)
            .zip(out_b.data_mut()[start..end].par_chunks_mut(width))
            .enumerate()
            .for_each(|(row_offset, (row_a, row_b))| {
                rasterize_row_quads(
                    &pair,
                    width,
                    &corners[row_offset],
                    &corners[row_offset + 1],
                    |x, [pa, pb]| {
                        row_a[x] = pa;
                        row_b[x] = pb;
                    },
                );
            });
    });
    (out_a, out_b)
}

pub(crate) fn rasterize_inverse_area_grid_with<F>(
    source: &GrayImage,
    width: usize,
    height: usize,
    map_corner: F,
) -> GrayImage
where
    F: Fn(usize, usize) -> Option<Point> + Sync,
{
    rasterize_gray_grid_with(source, 255, width, height, map_corner)
}

fn rasterize_gray_grid_with<F>(
    source: &GrayImage,
    outside: u8,
    width: usize,
    height: usize,
    map_corner: F,
) -> GrayImage
where
    F: Fn(usize, usize) -> Option<Point> + Sync,
{
    let mut output = GrayImage::new(width, height, outside);
    let wrapped = GrayWithFill {
        image: source,
        outside,
    };
    run_corner_batches(width, height, map_corner, |first_y, batch_rows, corners| {
        let start = first_y * width;
        let end = (first_y + batch_rows) * width;
        output.data_mut()[start..end]
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(row_offset, row)| {
                rasterize_row_quads(
                    &wrapped,
                    width,
                    &corners[row_offset],
                    &corners[row_offset + 1],
                    |x, pixel| row[x] = pixel,
                );
            });
    });
    output
}

pub(crate) fn rasterize_inverse_area_grid_rgb_with<F>(
    source: &RgbImage,
    width: usize,
    height: usize,
    map_corner: F,
) -> RgbImage
where
    F: Fn(usize, usize) -> Option<Point> + Sync,
{
    let mut output = RgbImage::new(width, height, [255; 3]);
    let row_len = width.saturating_mul(3);
    run_corner_batches(width, height, map_corner, |first_y, batch_rows, corners| {
        let start = first_y * row_len;
        let end = (first_y + batch_rows) * row_len;
        output.data_mut()[start..end]
            .par_chunks_mut(row_len)
            .enumerate()
            .for_each(|(row_offset, row)| {
                rasterize_row_quads(
                    source,
                    width,
                    &corners[row_offset],
                    &corners[row_offset + 1],
                    |x, pixel| row[x * 3..x * 3 + 3].copy_from_slice(&pixel),
                );
            });
    });
    output
}

trait RasterPixel: Copy + PartialEq + Send {
    type Accumulator;

    fn white() -> Self;
    fn accumulator() -> Self::Accumulator;
    fn add_weighted(accumulator: &mut Self::Accumulator, pixel: Self, weight: f64);
    fn resolve(accumulator: Self::Accumulator, area: f64) -> Self;
}

impl RasterPixel for u8 {
    type Accumulator = f64;
    fn white() -> Self {
        255
    }
    fn accumulator() -> Self::Accumulator {
        0.0
    }
    fn add_weighted(accumulator: &mut Self::Accumulator, pixel: Self, weight: f64) {
        *accumulator += weight * f64::from(pixel);
    }
    fn resolve(accumulator: Self::Accumulator, area: f64) -> Self {
        (accumulator / area).round().clamp(0.0, 255.0) as u8
    }
}

impl<const N: usize> RasterPixel for [u8; N] {
    type Accumulator = [f64; N];
    fn white() -> Self {
        [255; N]
    }
    fn accumulator() -> Self::Accumulator {
        [0.0; N]
    }
    fn add_weighted(accumulator: &mut Self::Accumulator, pixel: Self, weight: f64) {
        for c in 0..N {
            accumulator[c] += weight * f64::from(pixel[c]);
        }
    }
    fn resolve(accumulator: Self::Accumulator, area: f64) -> Self {
        accumulator.map(|value| (value / area).round().clamp(0.0, 255.0) as u8)
    }
}

trait RasterImage: Sync {
    type Pixel: RasterPixel;

    fn outside(&self) -> Self::Pixel {
        Self::Pixel::white()
    }
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn get(&self, x: usize, y: usize) -> Self::Pixel;
}

struct GrayWithFill<'a> {
    image: &'a GrayImage,
    outside: u8,
}

impl RasterImage for GrayWithFill<'_> {
    type Pixel = u8;
    fn outside(&self) -> u8 {
        self.outside
    }
    fn width(&self) -> usize {
        self.image.width()
    }
    fn height(&self) -> usize {
        self.image.height()
    }
    fn get(&self, x: usize, y: usize) -> u8 {
        self.image.get(x, y)
    }
}

struct GrayPairSource<'a> {
    a: &'a GrayImage,
    b: &'a GrayImage,
    b_outside: u8,
}

impl RasterImage for GrayPairSource<'_> {
    type Pixel = [u8; 2];
    fn outside(&self) -> [u8; 2] {
        [255, self.b_outside]
    }
    fn width(&self) -> usize {
        self.a.width()
    }
    fn height(&self) -> usize {
        self.a.height()
    }
    fn get(&self, x: usize, y: usize) -> [u8; 2] {
        [self.a.get(x, y), self.b.get(x, y)]
    }
}

impl RasterImage for RgbImage {
    type Pixel = [u8; 3];
    fn width(&self) -> usize {
        RgbImage::width(self)
    }
    fn height(&self) -> usize {
        RgbImage::height(self)
    }
    fn get(&self, x: usize, y: usize) -> Self::Pixel {
        RgbImage::get(self, x, y)
    }
}

/// Adjacent pixels share quad corners, and adjacent batches share their
/// boundary corner row. Evaluates every corner row `0..=height` once.
fn run_corner_batches<F, P>(width: usize, height: usize, map_corner: F, mut on_batch: P)
where
    F: Fn(usize, usize) -> Option<Point> + Sync,
    P: FnMut(usize, usize, &[Vec<Option<Point>>]),
{
    if width == 0 || height == 0 {
        return;
    }
    let rows_per_batch = parallel::current_num_threads()
        .max(1)
        .saturating_mul(2)
        .min(height);
    let fill_corner_row = |y: usize, row: &mut [Option<Point>]| {
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = map_corner(x, y);
        }
    };
    let mut corner_rows = vec![vec![None; width + 1]; rows_per_batch + 1];
    fill_corner_row(0, &mut corner_rows[0]);
    let mut first_y = 0usize;
    let mut prev_batch_rows = 0usize;
    while first_y < height {
        let batch_rows = (height - first_y).min(rows_per_batch);
        if first_y > 0 {
            corner_rows.swap(0, prev_batch_rows);
        }
        corner_rows[1..=batch_rows]
            .par_iter_mut()
            .enumerate()
            .for_each(|(offset, row)| fill_corner_row(first_y + 1 + offset, row));
        on_batch(first_y, batch_rows, &corner_rows);
        prev_batch_rows = batch_rows;
        first_y += batch_rows;
    }
}

#[inline]
fn rasterize_row_quads<I: RasterImage>(
    source: &I,
    width: usize,
    top: &[Option<Point>],
    bottom: &[Option<Point>],
    mut write: impl FnMut(usize, I::Pixel),
) {
    for x in 0..width {
        if let (Some(tl), Some(tr), Some(br), Some(bl)) =
            (top[x], top[x + 1], bottom[x + 1], bottom[x])
        {
            write(x, sample_quad(source, &[tl, tr, br, bl]));
        }
    }
}

#[cfg(test)]
fn mapped_quad_with<F>(output_to_source: &F, x: usize, y: usize) -> Option<[Point; 4]>
where
    F: Fn(Point) -> Option<Point>,
{
    Some([
        output_to_source(Point::new(x as f64, y as f64))?,
        output_to_source(Point::new((x + 1) as f64, y as f64))?,
        output_to_source(Point::new((x + 1) as f64, (y + 1) as f64))?,
        output_to_source(Point::new(x as f64, (y + 1) as f64))?,
    ])
}

#[derive(Clone, Copy)]
struct QuadBounds {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
}

impl QuadBounds {
    #[inline]
    fn from_quad(quad: &[Point; 4]) -> Self {
        Self {
            min_x: quad[0].x.min(quad[1].x).min(quad[2].x).min(quad[3].x),
            max_x: quad[0].x.max(quad[1].x).max(quad[2].x).max(quad[3].x),
            min_y: quad[0].y.min(quad[1].y).min(quad[2].y).min(quad[3].y),
            max_y: quad[0].y.max(quad[1].y).max(quad[2].y).max(quad[3].y),
        }
    }

    #[inline]
    fn uses_bilinear(self) -> bool {
        self.max_x - self.min_x <= 1.05 && self.max_y - self.min_y <= 1.05
    }
}

fn sample_quad<I: RasterImage>(source: &I, quad: &[Point; 4]) -> I::Pixel {
    let bounds = QuadBounds::from_quad(quad);
    if bounds.uses_bilinear() {
        let center = Point::new(
            (quad[0].x + quad[1].x + quad[2].x + quad[3].x) * 0.25,
            (quad[0].y + quad[1].y + quad[2].y + quad[3].y) * 0.25,
        );
        sample_bilinear(source, center, bounds)
    } else {
        integrate_quad(source, quad, bounds)
    }
}

fn sample_bilinear<I: RasterImage>(source: &I, point: Point, bounds: QuadBounds) -> I::Pixel {
    if source.width() == 0
        || source.height() == 0
        || bounds.max_x <= 0.0
        || bounds.max_y <= 0.0
        || bounds.min_x >= source.width() as f64
        || bounds.min_y >= source.height() as f64
    {
        return source.outside();
    }
    let x = (point.x - 0.5).clamp(0.0, source.width().saturating_sub(1) as f64);
    let y = (point.y - 0.5).clamp(0.0, source.height().saturating_sub(1) as f64);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(source.width() - 1);
    let y1 = (y0 + 1).min(source.height() - 1);
    let x_amount = x - x0 as f64;
    let y_amount = y - y0 as f64;
    let mut accumulator = I::Pixel::accumulator();
    I::Pixel::add_weighted(
        &mut accumulator,
        source.get(x0, y0),
        (1.0 - x_amount) * (1.0 - y_amount),
    );
    I::Pixel::add_weighted(
        &mut accumulator,
        source.get(x1, y0),
        x_amount * (1.0 - y_amount),
    );
    I::Pixel::add_weighted(
        &mut accumulator,
        source.get(x0, y1),
        (1.0 - x_amount) * y_amount,
    );
    I::Pixel::add_weighted(&mut accumulator, source.get(x1, y1), x_amount * y_amount);
    I::Pixel::resolve(accumulator, 1.0)
}

const MAX_CACHED_COLS: usize = 8;

fn integrate_quad<I: RasterImage>(source: &I, quad: &[Point; 4], bounds: QuadBounds) -> I::Pixel {
    let min_x = bounds.min_x.floor().max(0.0) as usize;
    let max_x = bounds.max_x.ceil().min(source.width() as f64) as usize;
    let min_y = bounds.min_y.floor().max(0.0) as usize;
    let max_y = bounds.max_y.ceil().min(source.height() as f64) as usize;
    if min_x >= max_x || min_y >= max_y {
        return source.outside();
    }

    // Bit-exact uniform fast path:
    // - When every pixel inside the bbox equals `source.outside()`, both
    //   `area > 1e-12` and the empty-area fallback return `outside`.
    // - When every pixel inside the bbox has the same non-outside value `first`,
    //   returning `first` is bit-exact whenever the quad lies inside
    //   `[0, W] x [0, H]` and its area exceeds `1e-12 * cells`, which guarantees
    //   at least one clipped cell has `coverage > 1e-12` and `(area * v / area).round() == v`.
    let first = source.get(min_x, min_y);
    let outside = source.outside();
    let uniform_allowed = first == outside
        || (bounds.min_x >= 0.0
            && bounds.min_y >= 0.0
            && bounds.max_x <= source.width() as f64
            && bounds.max_y <= source.height() as f64
            && polygon_area(quad) > 1e-12 * ((max_x - min_x).saturating_mul(max_y - min_y)) as f64);
    if uniform_allowed {
        let mut all_equal = true;
        'equal_check: for sy in min_y..max_y {
            for sx in min_x..max_x {
                if source.get(sx, sy) != first {
                    all_equal = false;
                    break 'equal_check;
                }
            }
        }
        if all_equal {
            return first;
        }
    }

    let quad_poly = ClipPolygon::from_quad(quad);
    let nx = max_x - min_x;
    let mut weighted = I::Pixel::accumulator();
    let mut area = 0.0;
    let mut scratch_a = ClipPolygon::default();
    let mut scratch_b = ClipPolygon::default();

    if nx <= MAX_CACHED_COLS {
        // Pre-clip the X strips once per column, then iterate row-major to keep
        // exact clip order (left, right, top, bottom) and accumulation order.
        let mut col_strips = [ClipPolygon::default(); MAX_CACHED_COLS];
        let mut col_y_bounds = [(f64::INFINITY, f64::NEG_INFINITY); MAX_CACHED_COLS];
        for dx in 0..nx {
            let sx = min_x + dx;
            clip_x_strip(
                &quad_poly,
                bounds,
                sx as f64,
                (sx + 1) as f64,
                &mut scratch_a,
                &mut col_strips[dx],
            );
            if col_strips[dx].len >= 3 {
                col_y_bounds[dx] = polygon_y_bounds(&col_strips[dx]);
            }
        }
        for sy in min_y..max_y {
            let top = sy as f64;
            let bottom = (sy + 1) as f64;
            for dx in 0..nx {
                let col_poly = &col_strips[dx];
                if col_poly.len < 3 {
                    continue;
                }
                let (col_min_y, col_max_y) = col_y_bounds[dx];
                let coverage = clip_y_area(
                    col_poly,
                    col_min_y,
                    col_max_y,
                    top,
                    bottom,
                    &mut scratch_a,
                    &mut scratch_b,
                );
                if coverage > 1e-12 {
                    I::Pixel::add_weighted(&mut weighted, source.get(min_x + dx, sy), coverage);
                    area += coverage;
                }
            }
        }
    } else {
        let mut col_poly = ClipPolygon::default();
        for sy in min_y..max_y {
            let top = sy as f64;
            let bottom = (sy + 1) as f64;
            for sx in min_x..max_x {
                clip_x_strip(
                    &quad_poly,
                    bounds,
                    sx as f64,
                    (sx + 1) as f64,
                    &mut scratch_a,
                    &mut col_poly,
                );
                if col_poly.len < 3 {
                    continue;
                }
                let (col_min_y, col_max_y) = polygon_y_bounds(&col_poly);
                let coverage = clip_y_area(
                    &col_poly,
                    col_min_y,
                    col_max_y,
                    top,
                    bottom,
                    &mut scratch_a,
                    &mut scratch_b,
                );
                if coverage > 1e-12 {
                    I::Pixel::add_weighted(&mut weighted, source.get(sx, sy), coverage);
                    area += coverage;
                }
            }
        }
    }

    if area > 1e-12 {
        I::Pixel::resolve(weighted, area)
    } else {
        source.outside()
    }
}

const MAX_CLIP_VERTICES: usize = 12;

#[derive(Clone, Copy)]
struct ClipPolygon {
    points: [Point; MAX_CLIP_VERTICES],
    len: usize,
}

impl ClipPolygon {
    #[inline]
    fn from_quad(quad: &[Point; 4]) -> Self {
        let mut points = [Point::default(); MAX_CLIP_VERTICES];
        points[0] = quad[0];
        points[1] = quad[1];
        points[2] = quad[2];
        points[3] = quad[3];
        Self { points, len: 4 }
    }

    #[inline]
    fn copy_from(&mut self, other: &Self) {
        self.len = other.len;
        self.points[..other.len].copy_from_slice(&other.points[..other.len]);
    }

    #[inline]
    fn push(&mut self, point: Point) {
        self.points[self.len] = point;
        self.len += 1;
    }

    #[inline]
    fn as_slice(&self) -> &[Point] {
        &self.points[..self.len]
    }
}

impl Default for ClipPolygon {
    fn default() -> Self {
        Self {
            points: [Point::default(); MAX_CLIP_VERTICES],
            len: 0,
        }
    }
}

#[inline]
fn clip_axis_min(src: &ClipPolygon, dst: &mut ClipPolygon, axis: u8, bound: f64) {
    dst.len = 0;
    let len = src.len;
    if len == 0 {
        return;
    }
    let mut previous = src.points[len - 1];
    let mut previous_value = if axis == 0 { previous.x } else { previous.y };
    let mut previous_inside = previous_value >= bound;
    for index in 0..len {
        let current = src.points[index];
        let current_value = if axis == 0 { current.x } else { current.y };
        let current_inside = current_value >= bound;
        if current_inside != previous_inside {
            let amount = (bound - previous_value) / (current_value - previous_value);
            dst.push(Point::new(
                previous.x + (current.x - previous.x) * amount,
                previous.y + (current.y - previous.y) * amount,
            ));
        }
        if current_inside {
            dst.push(current);
        }
        previous = current;
        previous_value = current_value;
        previous_inside = current_inside;
    }
}

#[inline]
fn clip_axis_max(src: &ClipPolygon, dst: &mut ClipPolygon, axis: u8, bound: f64) {
    dst.len = 0;
    let len = src.len;
    if len == 0 {
        return;
    }
    let mut previous = src.points[len - 1];
    let mut previous_value = if axis == 0 { previous.x } else { previous.y };
    let mut previous_inside = previous_value <= bound;
    for index in 0..len {
        let current = src.points[index];
        let current_value = if axis == 0 { current.x } else { current.y };
        let current_inside = current_value <= bound;
        if current_inside != previous_inside {
            let amount = (bound - previous_value) / (current_value - previous_value);
            dst.push(Point::new(
                previous.x + (current.x - previous.x) * amount,
                previous.y + (current.y - previous.y) * amount,
            ));
        }
        if current_inside {
            dst.push(current);
        }
        previous = current;
        previous_value = current_value;
        previous_inside = current_inside;
    }
}

#[inline]
fn clip_x_strip(
    quad_poly: &ClipPolygon,
    bounds: QuadBounds,
    left: f64,
    right: f64,
    scratch: &mut ClipPolygon,
    out: &mut ClipPolygon,
) {
    let need_left = bounds.min_x < left;
    let need_right = bounds.max_x > right;
    match (need_left, need_right) {
        (false, false) => out.copy_from(quad_poly),
        (true, false) => clip_axis_min(quad_poly, out, 0, left),
        (false, true) => clip_axis_max(quad_poly, out, 0, right),
        (true, true) => {
            clip_axis_min(quad_poly, scratch, 0, left);
            if scratch.len == 0 {
                out.len = 0;
            } else {
                clip_axis_max(scratch, out, 0, right);
            }
        }
    }
}

#[inline]
fn polygon_y_bounds(polygon: &ClipPolygon) -> (f64, f64) {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &point in polygon.as_slice() {
        min_y = min_y.min(point.y);
        max_y = max_y.max(point.y);
    }
    (min_y, max_y)
}

#[inline]
fn clip_y_area(
    col_poly: &ClipPolygon,
    col_min_y: f64,
    col_max_y: f64,
    top: f64,
    bottom: f64,
    scratch_a: &mut ClipPolygon,
    scratch_b: &mut ClipPolygon,
) -> f64 {
    if col_max_y <= top || col_min_y >= bottom {
        return 0.0;
    }
    let need_top = col_min_y < top;
    let need_bottom = col_max_y > bottom;
    match (need_top, need_bottom) {
        (false, false) => polygon_area(col_poly.as_slice()),
        (true, false) => {
            clip_axis_min(col_poly, scratch_a, 1, top);
            polygon_area(scratch_a.as_slice())
        }
        (false, true) => {
            clip_axis_max(col_poly, scratch_a, 1, bottom);
            polygon_area(scratch_a.as_slice())
        }
        (true, true) => {
            clip_axis_min(col_poly, scratch_a, 1, top);
            if scratch_a.len < 3 {
                return 0.0;
            }
            clip_axis_max(scratch_a, scratch_b, 1, bottom);
            polygon_area(scratch_b.as_slice())
        }
    }
}

#[inline]
fn polygon_area(points: &[Point]) -> f64 {
    let len = points.len();
    if len < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for index in 0..len - 1 {
        let a = points[index];
        let b = points[index + 1];
        sum += a.x * b.y - b.x * a.y;
    }
    let last = points[len - 1];
    let first = points[0];
    sum += last.x * first.y - first.x * last.y;
    sum.abs() * 0.5
}

fn homography_from_four(source: [Point; 4], target: [Point; 4]) -> Option<Projective> {
    let mut equations = vec![vec![0.0; 9]; 8];
    for index in 0..4 {
        let x = source[index].x;
        let y = source[index].y;
        let u = target[index].x;
        let v = target[index].y;
        equations[index * 2][0] = x;
        equations[index * 2][1] = y;
        equations[index * 2][2] = 1.0;
        equations[index * 2][6] = -u * x;
        equations[index * 2][7] = -u * y;
        equations[index * 2][8] = u;
        equations[index * 2 + 1][3] = x;
        equations[index * 2 + 1][4] = y;
        equations[index * 2 + 1][5] = 1.0;
        equations[index * 2 + 1][6] = -v * x;
        equations[index * 2 + 1][7] = -v * y;
        equations[index * 2 + 1][8] = v;
    }
    let values = solve(equations)?;
    Some(Projective {
        matrix: [
            [values[0], values[1], values[2]],
            [values[3], values[4], values[5]],
            [values[6], values[7], 1.0],
        ],
    })
}

fn solve(mut matrix: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let size = matrix.len();
    for pivot in 0..size {
        let best = (pivot..size)
            .max_by(|&a, &b| matrix[a][pivot].abs().total_cmp(&matrix[b][pivot].abs()))?;
        if matrix[best][pivot].abs() < 1e-12 {
            return None;
        }
        matrix.swap(pivot, best);
        let divisor = matrix[pivot][pivot];
        let (above, rest) = matrix.split_at_mut(pivot);
        let (pivot_row, below) = rest.split_first_mut()?;
        for value in &mut pivot_row[pivot..=size] {
            *value /= divisor;
        }
        for row in above.iter_mut().chain(below) {
            let factor = row[pivot];
            for (value, &coefficient) in row[pivot..=size].iter_mut().zip(&pivot_row[pivot..=size])
            {
                *value -= factor * coefficient;
            }
        }
    }
    Some(matrix.into_iter().map(|row| row[size]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curves() -> DewarpOptions {
        DewarpOptions {
            top_curve: (0..=8)
                .map(|step| {
                    let x = 10.0 + step as f64 * 20.0;
                    Point::new(
                        x,
                        15.0 + 10.0 * ((step as f64 / 8.0 - 0.5) * std::f64::consts::PI).cos(),
                    )
                })
                .collect(),
            bottom_curve: (0..=8)
                .map(|step| {
                    let x = 10.0 + step as f64 * 20.0;
                    Point::new(
                        x,
                        125.0 + 10.0 * ((step as f64 / 8.0 - 0.5) * std::f64::consts::PI).cos(),
                    )
                })
                .collect(),
            depth: 0.15,
        }
    }

    impl RasterImage for GrayImage {
        type Pixel = u8;
        fn width(&self) -> usize {
            GrayImage::width(self)
        }
        fn height(&self) -> usize {
            GrayImage::height(self)
        }
        fn get(&self, x: usize, y: usize) -> u8 {
            GrayImage::get(self, x, y)
        }
    }

    trait TestRasterOutput: RasterImage + Sized {
        fn new_white(width: usize, height: usize) -> Self;
        fn set_pixel(&mut self, x: usize, y: usize, pixel: Self::Pixel);
    }

    impl TestRasterOutput for GrayImage {
        fn new_white(width: usize, height: usize) -> Self {
            GrayImage::new(width, height, 255)
        }
        fn set_pixel(&mut self, x: usize, y: usize, pixel: u8) {
            self.set(x, y, pixel);
        }
    }

    impl TestRasterOutput for RgbImage {
        fn new_white(width: usize, height: usize) -> Self {
            RgbImage::new(width, height, [255; 3])
        }
        fn set_pixel(&mut self, x: usize, y: usize, pixel: [u8; 3]) {
            self.set(x, y, pixel);
        }
    }

    fn rasterize_serial<I, F>(source: &I, width: usize, height: usize, output_to_source: F) -> I
    where
        I: TestRasterOutput,
        F: Fn(Point) -> Option<Point>,
    {
        let mut output = I::new_white(width, height);
        for y in 0..height {
            for x in 0..width {
                if let Some(quad) = mapped_quad_with(&output_to_source, x, y) {
                    output.set_pixel(x, y, sample_quad(source, &quad));
                }
            }
        }
        output
    }

    fn nontrivial_warp(point: Point) -> Option<Point> {
        Some(Point::new(
            1.5 + point.x * (1.08 + 0.018 * point.y) + 0.04 * point.y,
            1.0 + point.y * (1.12 + 0.008 * point.x) + 0.18 * (point.x * 0.35).sin(),
        ))
    }

    #[test]
    fn endpoints_and_inverse_mapping_round_trip() {
        let model = DewarpModel::from_options(&curves()).unwrap();
        for &(u, v) in &[(0.0, 0.0), (1.0, 1.0), (0.35, 0.6)] {
            let source = model.map_unit_to_source(u, v).unwrap();
            let restored = model.map_source_to_unit_approx(source).unwrap();
            assert!((restored.x - u).abs() < 0.006);
            assert!((restored.y - v).abs() < 0.015);
        }
    }

    #[test]
    fn parallel_rasterizers_match_serial_reference_for_nontrivial_warp() {
        let mut gray = GrayImage::new(48, 36, 255);
        let mut rgb = RgbImage::new(48, 36, [255; 3]);
        for y in 0..36 {
            for x in 0..48 {
                let value = ((x * 37 + y * 61 + x * y * 3) % 256) as u8;
                gray.set(x, y, value);
                rgb.set(x, y, [value, value.wrapping_mul(3), value.wrapping_add(91)]);
            }
        }
        let expected_gray = rasterize_serial(&gray, 24, 20, nontrivial_warp);
        let expected_rgb = rasterize_serial(&rgb, 24, 20, nontrivial_warp);

        for thread_count in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(thread_count)
                .build()
                .unwrap();
            let actual_gray =
                pool.install(|| rasterize_inverse_area_with(&gray, 24, 20, nontrivial_warp));
            let actual_rgb =
                pool.install(|| rasterize_inverse_area_rgb_with(&rgb, 24, 20, nontrivial_warp));
            assert_eq!(actual_gray, expected_gray, "thread_count={thread_count}");
            assert_eq!(actual_rgb, expected_rgb, "thread_count={thread_count}");
        }
    }

    #[test]
    fn bilinear_fast_path_agrees_with_area_integration_near_identity() {
        let mut source = GrayImage::new(22, 18, 255);
        for y in 0..source.height() {
            for x in 0..source.width() {
                source.set(x, y, (x * 5 + y * 7 + x * y % 5) as u8);
            }
        }
        let near_identity = |point: Point| {
            Some(Point::new(
                1.0 + point.x * 0.995 + point.y * 0.004,
                1.0 + point.y * 1.002 + point.x * 0.003,
            ))
        };
        let adaptive = rasterize_inverse_area_with(&source, 18, 14, near_identity);
        let mut exact = GrayImage::new(18, 14, 255);
        for y in 0..14 {
            for x in 0..18 {
                let quad = mapped_quad_with(&near_identity, x, y).unwrap();
                let bounds = QuadBounds::from_quad(&quad);
                assert!(bounds.uses_bilinear());
                exact.set(x, y, integrate_quad(&source, &quad, bounds));
            }
        }
        let max_difference = adaptive
            .data()
            .iter()
            .zip(exact.data())
            .map(|(&left, &right)| left.abs_diff(right))
            .max()
            .unwrap();
        assert!(max_difference <= 2, "max_difference={max_difference}");
    }

    #[test]
    fn inverse_area_rasterizer_straightens_known_curves() {
        let model = DewarpModel::from_options(&curves()).unwrap();
        let mut source = GrayImage::new(180, 150, 255);
        for line in 1..5 {
            let v = line as f64 / 5.0;
            for step in 0..800 {
                let point = model.map_unit_to_source(step as f64 / 799.0, v).unwrap();
                let x = point.x.round() as usize;
                let y = point.y.round() as usize;
                if x < 180 && y < 150 {
                    source.set(x, y, 0);
                    if y + 1 < 150 {
                        source.set(x, y + 1, 0);
                    }
                }
            }
        }
        let output = rasterize_inverse_area(&source, &model, 160, 110);
        for line in 1..5 {
            let expected: usize = line * 22;
            let deviations: Vec<f64> = (5..155)
                .filter_map(|x| {
                    (expected.saturating_sub(3)..=(expected + 3).min(109))
                        .min_by_key(|&y| output.get(x, y))
                        .map(|y| y as f64 - expected as f64)
                })
                .collect();
            let rms = (deviations.iter().map(|value| value * value).sum::<f64>()
                / deviations.len() as f64)
                .sqrt();
            assert!(rms < 1.8, "rms={rms}");
        }
    }

    #[test]
    fn rejects_folded_crossing_and_reversed_directrices_with_specific_errors() {
        for folded_x in [35.0, 45.0, 55.0] {
            let folded = DewarpOptions {
                top_curve: vec![
                    Point::new(0.0, 0.0),
                    Point::new(70.0, 4.0),
                    Point::new(folded_x, 2.0),
                    Point::new(100.0, 0.0),
                ],
                bottom_curve: vec![Point::new(0.0, 100.0), Point::new(100.0, 100.0)],
                depth: 0.0,
            };
            assert!(matches!(
                DewarpModel::from_options(&folded),
                Err(DewarpModelError::NonMonotonicX { directrix: "top" })
            ));
        }

        for overlap in [0.0, -5.0, -20.0] {
            let crossing = DewarpOptions {
                top_curve: vec![
                    Point::new(0.0, 0.0),
                    Point::new(50.0, 55.0),
                    Point::new(100.0, 0.0),
                ],
                bottom_curve: vec![
                    Point::new(0.0, 100.0),
                    Point::new(50.0, 55.0 + overlap),
                    Point::new(100.0, 100.0),
                ],
                depth: 0.0,
            };
            assert!(matches!(
                DewarpModel::from_options(&crossing),
                Err(DewarpModelError::CurveSeparation)
            ));
        }

        let mut reversed = curves();
        reversed.top_curve.reverse();
        reversed.bottom_curve.reverse();
        assert!(matches!(
            DewarpModel::from_options(&reversed),
            Err(DewarpModelError::EndpointOrder)
        ));
    }

    #[test]
    fn rejects_weak_endpoint_order_jacobian_folds_and_excessive_magnification() {
        let weak_corner = DewarpOptions {
            top_curve: vec![Point::new(0.0, 0.0), Point::new(100.0, 0.0)],
            bottom_curve: vec![Point::new(99.9, 100.0), Point::new(100.0, 100.0)],
            depth: 0.0,
        };
        assert!(matches!(
            DewarpModel::from_options(&weak_corner),
            Err(DewarpModelError::EndpointOrder)
        ));

        let jacobian_fold = DewarpOptions {
            top_curve: vec![
                Point::new(0.0, 0.0),
                Point::new(1.0, 10.0),
                Point::new(100.0, 0.0),
            ],
            bottom_curve: vec![
                Point::new(0.0, 20.0),
                Point::new(99.0, 10.1),
                Point::new(100.0, 20.0),
            ],
            depth: 0.0,
        };
        assert!(matches!(
            DewarpModel::from_options(&jacobian_fold),
            Err(DewarpModelError::NonPositiveJacobian)
        ));

        let excessive = DewarpOptions {
            top_curve: vec![Point::new(0.0, 0.0), Point::new(100.0, 0.0)],
            bottom_curve: vec![Point::new(0.0, 100.0), Point::new(100.0, 100.0)],
            depth: -0.9,
        };
        assert!(matches!(
            DewarpModel::from_options(&excessive),
            Err(DewarpModelError::ExcessiveMagnification)
        ));
    }

    #[test]
    fn valid_fixture_models_remain_valid_across_safe_depths() {
        for depth in [-0.5, 0.0, 0.15, 0.5, 1.0] {
            let mut fixture = curves();
            fixture.depth = depth;
            DewarpModel::from_options(&fixture)
                .unwrap_or_else(|error| panic!("depth={depth} unexpectedly failed: {error}"));
        }
    }

    fn clip_to_rect_reference(
        quad: &[Point; 4],
        left: f64,
        top: f64,
        right: f64,
        bottom: f64,
    ) -> ClipPolygon {
        let mut polygon = ClipPolygon::from_quad(quad);
        let mut output = ClipPolygon::default();
        for (axis, bound, keep_greater) in [
            (0, left, true),
            (0, right, false),
            (1, top, true),
            (1, bottom, false),
        ] {
            if polygon.len == 0 {
                break;
            }
            output.len = 0;
            for index in 0..polygon.len {
                let current = polygon.points[index];
                let previous = polygon.points[(index + polygon.len - 1) % polygon.len];
                let current_value = if axis == 0 { current.x } else { current.y };
                let previous_value = if axis == 0 { previous.x } else { previous.y };
                let current_inside = if keep_greater {
                    current_value >= bound
                } else {
                    current_value <= bound
                };
                let previous_inside = if keep_greater {
                    previous_value >= bound
                } else {
                    previous_value <= bound
                };
                if current_inside != previous_inside {
                    let amount = (bound - previous_value) / (current_value - previous_value);
                    output.push(Point::new(
                        previous.x + (current.x - previous.x) * amount,
                        previous.y + (current.y - previous.y) * amount,
                    ));
                }
                if current_inside {
                    output.push(current);
                }
            }
            std::mem::swap(&mut polygon, &mut output);
        }
        polygon
    }

    fn integrate_quad_reference<I: RasterImage>(
        source: &I,
        quad: &[Point; 4],
        bounds: QuadBounds,
    ) -> I::Pixel {
        let min_x = bounds.min_x.floor().max(0.0) as usize;
        let max_x = bounds.max_x.ceil().min(source.width() as f64) as usize;
        let min_y = bounds.min_y.floor().max(0.0) as usize;
        let max_y = bounds.max_y.ceil().min(source.height() as f64) as usize;
        let mut weighted = I::Pixel::accumulator();
        let mut area = 0.0;
        for sy in min_y..max_y {
            for sx in min_x..max_x {
                let clipped = clip_to_rect_reference(
                    quad,
                    sx as f64,
                    sy as f64,
                    (sx + 1) as f64,
                    (sy + 1) as f64,
                );
                let coverage = polygon_area(clipped.as_slice());
                if coverage > 1e-12 {
                    I::Pixel::add_weighted(&mut weighted, source.get(sx, sy), coverage);
                    area += coverage;
                }
            }
        }
        if area > 1e-12 {
            I::Pixel::resolve(weighted, area)
        } else {
            I::Pixel::white()
        }
    }

    #[test]
    fn optimized_integrate_quad_is_bit_identical_to_reference_across_rotations_curves_and_edges() {
        // 1. Rotated page with uniform white paper, solid dark ink block, 1-px black dot,
        //    and high-contrast edges across angles crossing the 2.95 deg bilinear cliff.
        let mut gray = GrayImage::new(64, 64, 255);
        let mut rgb = RgbImage::new(64, 64, [255; 3]);
        // Solid dark block (exercises non-white uniform bbox fast path).
        for y in 8..22 {
            for x in 8..22 {
                gray.set(x, y, 24);
                rgb.set(x, y, [24, 60, 110]);
            }
        }
        // Single 1-px black dot on white paper (must preserve exact area-integrated gray).
        gray.set(32, 32, 0);
        rgb.set(32, 32, [0, 0, 0]);
        // Textured/gradient region (exercises non-uniform polygon clipping).
        for y in 38..60 {
            for x in 10..56 {
                let v = ((x * 29 + y * 53 + x * y) % 256) as u8;
                gray.set(x, y, v);
                rgb.set(x, y, [v, v.wrapping_add(73), v.wrapping_mul(5)]);
            }
        }

        for deg in [3.0_f64, 3.2, 5.0, 15.0, 45.0] {
            let rad = deg.to_radians();
            let (s, c) = rad.sin_cos();
            let rotate = move |point: Point| {
                let dx = point.x - 32.0;
                let dy = point.y - 32.0;
                Some(Point::new(32.0 + dx * c - dy * s, 32.0 + dx * s + dy * c))
            };
            for y in 0..64 {
                for x in 0..64 {
                    let quad = mapped_quad_with(&rotate, x, y).unwrap();
                    let bounds = QuadBounds::from_quad(&quad);
                    assert_eq!(
                        integrate_quad(&gray, &quad, bounds),
                        integrate_quad_reference(&gray, &quad, bounds),
                        "gray mismatch at deg={deg} ({x},{y})"
                    );
                    assert_eq!(
                        integrate_quad(&rgb, &quad, bounds),
                        integrate_quad_reference(&rgb, &quad, bounds),
                        "rgb mismatch at deg={deg} ({x},{y})"
                    );
                }
            }
        }

        // 2. Curved dewarp model over the same gray/rgb fixtures.
        let model = DewarpModel::from_options(&curves()).unwrap();
        let mut curved_src = GrayImage::new(180, 150, 255);
        for y in 15..135 {
            for x in 10..170 {
                if (x + y) % 19 == 0 || (x > 60 && x < 90 && y > 40 && y < 70) {
                    curved_src.set(x, y, ((x * 13 + y * 7) % 200) as u8);
                }
            }
        }
        let warp = |point: Point| model.map_unit_to_source(point.x / 80.0, point.y / 60.0);
        for y in 0..60 {
            for x in 0..80 {
                let Some(quad) = mapped_quad_with(&warp, x, y) else {
                    continue;
                };
                let bounds = QuadBounds::from_quad(&quad);
                assert_eq!(
                    integrate_quad(&curved_src, &quad, bounds),
                    integrate_quad_reference(&curved_src, &quad, bounds),
                    "curved mismatch at ({x},{y})"
                );
            }
        }

        // 3. Edge cases: out-of-bounds, partially out-of-bounds, degenerate zero-area,
        //    sub-threshold tiny quad on dark uniform background, large downscale (>8 cols),
        //    and self-intersecting bowtie quad.
        let dark = GrayImage::new(32, 32, 42);
        let edge_quads: [[Point; 4]; 8] = [
            // Completely outside image
            [
                Point::new(-5.0, -5.0),
                Point::new(-2.0, -5.0),
                Point::new(-2.0, -2.0),
                Point::new(-5.0, -2.0),
            ],
            // Bbox overlaps [0,1]x[0,1] but diagonal polygon misses image completely
            [
                Point::new(-1.0, 0.2),
                Point::new(-0.8, 0.2),
                Point::new(0.2, -0.8),
                Point::new(0.2, -1.0),
            ],
            // Partially overlapping left/top border on dark background
            [
                Point::new(-0.5, -0.5),
                Point::new(1.5, -0.5),
                Point::new(1.5, 1.5),
                Point::new(-0.5, 1.5),
            ],
            // Degenerate zero-area collinear quad inside dark uniform region
            [
                Point::new(5.0, 5.0),
                Point::new(7.0, 7.0),
                Point::new(9.0, 9.0),
                Point::new(6.0, 6.0),
            ],
            // Tiny sub-1e-12 quad inside dark uniform region (must return white!)
            [
                Point::new(10.2, 10.2),
                Point::new(10.2 + 1e-7, 10.2),
                Point::new(10.2 + 1e-7, 10.2 + 1e-7),
                Point::new(10.2, 10.2 + 1e-7),
            ],
            // Large >8-column footprint on textured image
            [
                Point::new(10.3, 38.4),
                Point::new(24.7, 39.2),
                Point::new(23.9, 51.6),
                Point::new(9.8, 50.8),
            ],
            // Bowtie / self-intersecting quad on textured image
            [
                Point::new(12.2, 40.2),
                Point::new(15.8, 43.8),
                Point::new(15.8, 40.2),
                Point::new(12.2, 43.8),
            ],
            // 1-px single-cell uniform dark quad
            [
                Point::new(10.1, 10.1),
                Point::new(10.9, 10.1),
                Point::new(10.9, 10.9),
                Point::new(10.1, 10.9),
            ],
        ];
        for (idx, quad) in edge_quads.iter().enumerate() {
            let bounds = QuadBounds::from_quad(quad);
            assert_eq!(
                integrate_quad(&dark, quad, bounds),
                integrate_quad_reference(&dark, quad, bounds),
                "dark edge quad #{idx}"
            );
            assert_eq!(
                integrate_quad(&gray, quad, bounds),
                integrate_quad_reference(&gray, quad, bounds),
                "gray edge quad #{idx}"
            );
        }
    }

    #[test]
    fn separable_coordinate_table_and_batch_reuse_match_serial_reference() {
        let model = DewarpModel::from_options(&curves()).unwrap();
        let mut source = GrayImage::new(180, 150, 210);
        for y in 0..150 {
            for x in 0..180 {
                if ((40..120).contains(&x) && (30..75).contains(&y)) || (x + y) % 17 == 0 {
                    source.set(x, y, ((x * 19 + y * 31) % 240) as u8);
                }
            }
        }
        let expected = rasterize_serial(&source, 160, 111, |point| {
            model.map_unit_to_source(point.x / 160.0, point.y / 111.0)
        });
        for thread_count in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(thread_count)
                .build()
                .unwrap();
            let actual = pool.install(|| rasterize_inverse_area(&source, &model, 160, 111));
            assert_eq!(actual, expected, "thread_count={thread_count}");
        }
    }

    #[test]
    fn all_equal_integrate_quad_matches_reference_on_non_white_uniform_and_curved_inputs() {
        let uniform_gray = GrayImage::new(180, 150, 137);
        let uniform_rgb = RgbImage::new(180, 150, [42, 119, 203]);
        let model = DewarpModel::from_options(&curves()).unwrap();
        let warp = |point: Point| model.map_unit_to_source(point.x / 90.0, point.y / 70.0);
        for y in 0..70 {
            for x in 0..90 {
                let Some(quad) = mapped_quad_with(&warp, x, y) else {
                    continue;
                };
                let bounds = QuadBounds::from_quad(&quad);
                assert_eq!(
                    integrate_quad(&uniform_gray, &quad, bounds),
                    integrate_quad_reference(&uniform_gray, &quad, bounds),
                    "uniform gray mismatch at ({x},{y})"
                );
                assert_eq!(
                    integrate_quad(&uniform_rgb, &quad, bounds),
                    integrate_quad_reference(&uniform_rgb, &quad, bounds),
                    "uniform rgb mismatch at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn map_source_to_unit_approx_cached_stations_match_direct_sampling_exact() {
        let model = DewarpModel::from_options(&curves()).unwrap();
        let reference = |source: Point| -> Option<Point> {
            let normalized = model.homography.apply(source)?;
            let mut best = Point::new(0.0, 0.0);
            let mut best_distance = f64::INFINITY;
            for step in 0..=256 {
                let u = step as f64 / 256.0;
                let top = model.top.sample(u);
                let bottom = model.bottom.sample(u);
                let dx = bottom.x - top.x;
                let dy = bottom.y - top.y;
                let length2 = dx * dx + dy * dy;
                if length2 <= 1e-12 {
                    continue;
                }
                let projected =
                    ((normalized.x - top.x) * dx + (normalized.y - top.y) * dy) / length2;
                let point = Point::new(top.x + dx * projected, top.y + dy * projected);
                let distance = (point.x - normalized.x).powi(2) + (point.y - normalized.y).powi(2);
                if distance < best_distance {
                    let p = projected.clamp(0.0, 1.0);
                    let v = p * (1.0 + model.depth) / (1.0 + p * model.depth);
                    best = Point::new(u, v);
                    best_distance = distance;
                }
            }
            Some(best)
        };
        for row in 0..16 {
            for col in 0..24 {
                let p = Point::new(5.0 + col as f64 * 8.5, 5.0 + row as f64 * 10.5);
                let got = model.map_source_to_unit_approx(p).unwrap();
                let want = reference(p).unwrap();
                assert_eq!(got.x.to_bits(), want.x.to_bits(), "x mismatch at {p:?}");
                assert_eq!(got.y.to_bits(), want.y.to_bits(), "y mismatch at {p:?}");
            }
        }
    }
}
