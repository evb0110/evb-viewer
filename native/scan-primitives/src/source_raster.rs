//! Source rasters of admitted scan painting programs, pixel for pixel as
//! desktop's bundled `pdftoppm` renders them.
//!
//! Desktop rasterizes a source page with Poppler before cleanup; the browser
//! must hand cleanup the same pixels, or detection, Auto's choice and lossless
//! placement drift. This module covers only the painting programs a scan
//! actually uses: axis-aligned, positively scaled images and image stencils,
//! with an optional same-size one-bit soft mask, painted normally and opaquely
//! onto the page. Its arithmetic follows the measured behavioural contract
//! written for this purpose (exact integer sums and fixed-point divisors,
//! binary64 recurrences, the fused bilinear step, the two paper flattening
//! rules); anything outside it is [`SourceRasterError::Unsupported`], and the
//! caller renders that page with its general renderer instead.

use std::fmt;

/// 2^23, the fixed-point scale of the averaging divisors.
const FIXED_POINT_ONE: u64 = 1 << 23;
/// The largest averaging group whose byte sum fits an unsigned 32-bit sum.
const MAX_GROUP_PIXELS: u64 = 16_843_009;
const MIN_DETERMINANT: f64 = 0.000_001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRasterError {
    /// A valid program this module does not reproduce; use the general renderer.
    Unsupported(&'static str),
    Invalid(String),
    TooLarge(String),
}

impl fmt::Display for SourceRasterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(reason) => write!(formatter, "unsupported scan raster: {reason}"),
            Self::Invalid(reason) => write!(formatter, "invalid scan raster request: {reason}"),
            Self::TooLarge(reason) => write!(formatter, "scan raster too large: {reason}"),
        }
    }
}

impl std::error::Error for SourceRasterError {}

type Result<T> = std::result::Result<T, SourceRasterError>;

/// A PDF affine six-tuple `[a, b, c, d, e, f]`: `x' = a x + c y + e`, `y' = b x + d y + f`.
pub type Affine = [f64; 6];

/// How the page is resolved, as `pdftoppm -r` or `-scale-to` request it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resolution {
    Dpi(f64),
    /// Browser page viewport, in device pixels per PDF user unit.
    ViewportScale(f64),
    ScaleTo(u32),
}

/// An integer region of the rotated, scaled page in top-down device pixels;
/// a zero width or height means the rest of the page in that axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slice {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageBox {
    /// `[left, bottom, right, top]` of the selected (crop or media) box.
    pub rect: [f64; 4],
    /// 0, 90, 180 or 270.
    pub rotation: u16,
}

/// The output bitmap and the PDF-user-space to top-down device transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageGrid {
    /// Selected box before rotation, scaling, slicing or pixel rounding.
    pub page_rect: [f64; 4],
    pub width: usize,
    pub height: usize,
    pub device: Affine,
}

impl PageGrid {
    /// The source window OCR can copy without diverging from PDF.js.
    pub fn native_window(
        &self,
        placement: Affine,
        width: u32,
        height: u32,
    ) -> Option<(usize, usize)> {
        // PDF.js reduces the source *before* cropping when the intermediate
        // RGBA canvas exceeds 128 MiB. Even a small visible crop can then
        // contain resampled pixels. Check the original plane, not the output.
        if u64::from(width) * u64::from(height) > 128 * 1024 * 1024 / 4 || width.max(height) > 32768
        {
            return None;
        }
        self.aligned_window(placement, width, height)
    }

    /// Source samples covering this grid without rotation or scaling. Snap
    /// both image edges independently. Cleanup has already budgeted and
    /// decoded the plane, so it does not need a PDF.js intermediate canvas.
    pub fn aligned_window(
        &self,
        placement: Affine,
        width: u32,
        height: u32,
    ) -> Option<(usize, usize)> {
        let [a, b, c, d, e, f] = compose(self.device, placement);
        if b != 0.0 || c != 0.0 || a <= 0.0 || d >= 0.0 {
            return None;
        }
        let origin = |start: f64, end: f64, samples: u32, extent: usize| {
            let first = start.round();
            let last = first + f64::from(samples);
            (first <= 0.0
                && last >= extent as f64
                && (start - first).abs() < 0.5
                && (end - last).abs() < 0.5)
                .then_some((-first) as usize)
        };
        Some((
            origin(e, a + e, width, self.width)?,
            origin(f + d, f, height, self.height)?,
        ))
    }
}

pub fn page_grid(page: PageBox, resolution: Resolution, slice: Option<Slice>) -> Result<PageGrid> {
    let [left, bottom, right, top] = page.rect;
    if !page.rect.iter().all(|value| value.is_finite()) || right <= left || top <= bottom {
        return Err(SourceRasterError::Invalid(
            "page box must be finite and ordered".into(),
        ));
    }
    let rotated = match page.rotation {
        0 | 180 => false,
        90 | 270 => true,
        _ => {
            return Err(SourceRasterError::Unsupported(
                "page rotation is not a quarter turn",
            ))
        }
    };
    let (point_width, point_height) = (right - left, top - bottom);
    // The unrotated extent, as the utility evaluates it.
    let (s, r, mut extent_width, mut extent_height) = match resolution {
        Resolution::Dpi(dpi) => {
            if !(dpi.is_finite() && dpi > 0.0) {
                return Err(SourceRasterError::Invalid(
                    "resolution must be positive".into(),
                ));
            }
            (
                dpi / 72.0,
                72.0 / dpi,
                (point_width * dpi) / 72.0,
                (point_height * dpi) / 72.0,
            )
        }
        Resolution::ViewportScale(scale) => {
            if !(scale.is_finite() && scale > 0.0) {
                return Err(SourceRasterError::Invalid(
                    "viewport scale must be positive".into(),
                ));
            }
            // PageViewport applies the scale before ceil. Reordering the division
            // loses a pixel at common sizes, e.g. 792 pt at 150 DPI.
            (
                scale,
                1.0 / scale,
                point_width * scale,
                point_height * scale,
            )
        }
        Resolution::ScaleTo(pixels) => {
            if pixels == 0 {
                return Err(SourceRasterError::Invalid(
                    "scale-to must be positive".into(),
                ));
            }
            let pixels = f64::from(pixels);
            let dpi = (72.0 * pixels) / point_width.max(point_height);
            if point_width > point_height {
                (dpi / 72.0, 72.0 / dpi, pixels, point_height * (dpi / 72.0))
            } else {
                (dpi / 72.0, 72.0 / dpi, point_width * (dpi / 72.0), pixels)
            }
        }
    };
    if rotated {
        std::mem::swap(&mut extent_width, &mut extent_height);
    }
    let full_width = ceil_pixels(extent_width)?;
    let full_height = ceil_pixels(extent_height)?;
    let (x, y, width, height) = match slice {
        None => (0, 0, full_width, full_height),
        Some(slice) => {
            let (x, y) = (slice.x as usize, slice.y as usize);
            if x >= full_width || y >= full_height {
                return Err(SourceRasterError::Invalid(
                    "slice starts outside the page".into(),
                ));
            }
            let clamp =
                |offset: usize, requested: u32, full: usize, extent: f64| -> Result<usize> {
                    let requested = if requested == 0 {
                        full
                    } else {
                        requested as usize
                    };
                    if (offset + requested) as f64 > extent {
                        ceil_pixels(extent - offset as f64)
                    } else {
                        Ok(requested)
                    }
                };
            (
                x,
                y,
                clamp(x, slice.width, full_width, extent_width)?,
                clamp(y, slice.height, full_height, extent_height)?,
            )
        }
    };
    // The PDF-space box of the slice, then the device transform built from it.
    let (sx, sy, sxu, syv) = (x as f64, y as f64, (x + width) as f64, (y + height) as f64);
    let [l, b, rgt, t] = match page.rotation {
        0 => [left + r * sx, top - r * syv, left + r * sxu, top - r * sy],
        90 => [
            left + r * sy,
            bottom + r * sx,
            left + r * syv,
            bottom + r * sxu,
        ],
        180 => [
            right - r * sxu,
            bottom + r * sy,
            right - r * sx,
            bottom + r * syv,
        ],
        _ => [right - r * syv, top - r * sxu, right - r * sy, top - r * sx],
    };
    let device = match page.rotation {
        0 => [s, 0.0, 0.0, -s, -s * l, s * t],
        90 => [0.0, s, s, 0.0, -s * b, -s * l],
        180 => [-s, 0.0, 0.0, s, s * rgt, -s * b],
        _ => [0.0, -s, -s, 0.0, s * t, s * rgt],
    };
    Ok(PageGrid {
        page_rect: page.rect,
        width,
        height,
        device,
    })
}

fn ceil_pixels(extent: f64) -> Result<usize> {
    let pixels = extent.ceil();
    if !(pixels.is_finite() && pixels >= 1.0 && pixels <= f64::from(u32::MAX)) {
        return Err(SourceRasterError::Invalid(
            "page extent is empty or unbounded".into(),
        ));
    }
    Ok(pixels as usize)
}

/// A decoded source plane at its original size: one gray byte or three RGB
/// bytes per pixel, rows top to bottom, after the PDF Decode map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub samples: Vec<u8>,
    pub interpolate: bool,
}

/// One paint of the admitted program, in painting order.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// Opaque source pixels aligned one-to-one with the page grid.
    NativeImage { image: Plane, x: usize, y: usize },
    /// An image painted opaquely, or through its own same-size gray soft mask.
    Image {
        image: Plane,
        soft_mask: Option<Plane>,
        /// The image unit square's placement in PDF user space.
        placement: Affine,
    },
    /// An image stencil: one coverage byte (0 or 1) per source pixel, painted in `fill`.
    Stencil {
        coverage: Plane,
        fill: [u8; 3],
        placement: Affine,
    },
}

/// Most page rows composited at once.
const BAND_ROWS: usize = 128;
/// Working bytes of one band, four a pixel (color and coverage): 128 rows of a
/// 4,096-pixel-wide page. Wider pages composite fewer rows at a time.
const BAND_BYTES: usize = 4 * 4096 * BAND_ROWS;

/// The page raster for an admitted paint program: `width * height * 3` RGB bytes.
pub fn rasterize(grid: &PageGrid, paints: &[Paint], max_pixels: usize) -> Result<Vec<u8>> {
    let raster = Raster::prepare(grid, paints, max_pixels)?;
    let mut rgb = Vec::with_capacity(grid.width * grid.height * 3);
    raster.write_rows(|rows| {
        rgb.extend_from_slice(rows);
        Ok::<_, SourceRasterError>(())
    })?;
    Ok(rgb)
}

/// An admitted paint program proven to rasterize: every paint is validated
/// and scaled to its rectangle, so writing its rows fails only in the sink.
pub struct Raster<'p> {
    width: usize,
    height: usize,
    layers: Vec<Layer<'p>>,
}

impl<'p> Raster<'p> {
    /// Checks every paint in painting order and reports the first failure
    /// exactly as painting the whole page would.
    pub fn prepare(grid: &PageGrid, paints: &'p [Paint], max_pixels: usize) -> Result<Self> {
        grid.width
            .checked_mul(grid.height)
            .filter(|&pixels| pixels <= max_pixels)
            .ok_or_else(|| {
                SourceRasterError::TooLarge("page raster exceeds its pixel budget".into())
            })?;
        let mut raster = Self {
            width: grid.width,
            height: grid.height,
            layers: Vec::with_capacity(paints.len()),
        };
        let mut failure = None;
        for paint in paints {
            match Layer::new(grid, paint) {
                Ok(Some(layer)) => raster.layers.push(layer),
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // Only partial paints overlapping on untouched paper fail while
        // painting; when they might, a sink-less pass finds out first, so an
        // earlier paint's failure still wins and no row is written for a
        // page that fails.
        if raster.partial_paints_may_overlap() {
            raster.write_rows(|_| Ok::<_, SourceRasterError>(()))?;
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(raster),
        }
    }

    /// Hands the raster to `sink` top to bottom as whole RGB rows, a bounded
    /// band at a time.
    pub fn write_rows<E: From<SourceRasterError>>(
        &self,
        sink: impl FnMut(&[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let band_rows = (BAND_BYTES / self.width.saturating_mul(4)).clamp(1, BAND_ROWS);
        self.write_bands(band_rows, sink)
    }

    fn write_bands<E: From<SourceRasterError>>(
        &self,
        band_rows: usize,
        mut sink: impl FnMut(&[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let mut band = Band {
            width: self.width,
            top: 0,
            color: Vec::with_capacity(band_rows * self.width * 3),
            alpha: Vec::with_capacity(band_rows * self.width),
        };
        let (mut values, mut coverage) = (Vec::new(), Vec::new());
        for top in (0..self.height).step_by(band_rows) {
            let rows = band_rows.min(self.height - top);
            band.top = top;
            band.color.clear();
            band.color.resize(rows * self.width * 3, 255);
            band.alpha.clear();
            band.alpha.resize(rows * self.width, 0);
            for layer in &self.layers {
                let visible_rows = layer.target.rows_within(top..top + rows);
                if visible_rows.is_empty() {
                    continue;
                }
                match &layer.paint {
                    LayerPaint::Opaque { color } => {
                        color.scale_rows(visible_rows.clone(), &mut values);
                        band.paint_opaque(&layer.target, visible_rows, &values, color.channels());
                    }
                    LayerPaint::Partial { alpha, fill } => {
                        alpha.scale_rows(visible_rows.clone(), &mut coverage);
                        match fill {
                            Fill::Solid(fill) => {
                                band.paint_masked(&layer.target, visible_rows, &coverage, |_| {
                                    *fill
                                })?;
                            }
                            Fill::Image(image) => {
                                image.scale_rows(visible_rows.clone(), &mut values);
                                let channels = image.channels();
                                band.paint_masked(
                                    &layer.target,
                                    visible_rows,
                                    &coverage,
                                    |index| pixel_color(&values, channels, index),
                                )?;
                            }
                        }
                    }
                }
            }
            band.flatten();
            sink(&band.color)?;
        }
        Ok(())
    }

    /// Whether two partial paints may land on the same untouched pixel. An
    /// opaque paint over the whole page leaves no untouched pixel after it.
    fn partial_paints_may_overlap(&self) -> bool {
        let mut partial: Vec<&Target> = Vec::new();
        for layer in &self.layers {
            match layer.paint {
                LayerPaint::Opaque { .. } => {
                    if layer.target.covers(self.width, self.height) {
                        return false;
                    }
                }
                LayerPaint::Partial { .. } => {
                    if partial
                        .iter()
                        .any(|earlier| earlier.intersects(&layer.target))
                    {
                        return true;
                    }
                    partial.push(&layer.target);
                }
            }
        }
        false
    }
}

/// One visible paint, scaled to its rectangle.
struct Layer<'p> {
    target: Target,
    paint: LayerPaint<'p>,
}

enum LayerPaint<'p> {
    Opaque {
        color: Scaler<'p>,
    },
    /// Painted through its coverage, which may be partial.
    Partial {
        alpha: Scaler<'p>,
        fill: Fill<'p>,
    },
}

enum Fill<'p> {
    Solid([u8; 3]),
    Image(Scaler<'p>),
}

impl<'p> Layer<'p> {
    /// The paint's checks in painting order; `None` when no pixel is visible.
    fn new(grid: &PageGrid, paint: &'p Paint) -> Result<Option<Self>> {
        match paint {
            Paint::NativeImage { image: plane, x, y } => {
                validate_plane(plane, &[1, 3])?;
                let (width, height) = (grid.width, grid.height);
                if x.checked_add(width).is_none_or(|end| end > plane.width)
                    || y.checked_add(height).is_none_or(|end| end > plane.height)
                {
                    return Err(SourceRasterError::Unsupported(
                        "decoded image dimensions differ from page",
                    ));
                }
                Ok(Some(Self {
                    target: Target {
                        left: 0,
                        top: 0,
                        width,
                        height,
                        visible_x: 0..width,
                        visible_y: 0..height,
                    },
                    paint: LayerPaint::Opaque {
                        color: Scaler {
                            plane,
                            visible_width: width,
                            method: ScaleMethod::Native { x: *x, y: *y },
                        },
                    },
                }))
            }
            Paint::Image {
                image,
                soft_mask,
                placement,
            } => {
                validate_plane(image, &[1, 3])?;
                let target = Target::new(grid, *placement)?;
                let color = Scaler::new(&target, image, ScaleRule::Image)?;
                let paint = match soft_mask {
                    None => color.map(|color| LayerPaint::Opaque { color }),
                    Some(mask) => {
                        validate_plane(mask, &[1])?;
                        if (mask.width, mask.height) != (image.width, image.height) {
                            return Err(SourceRasterError::Unsupported(
                                "soft mask differs from its image in size",
                            ));
                        }
                        let alpha = Scaler::new(&target, mask, ScaleRule::Image)?;
                        color.zip(alpha).map(|(color, alpha)| LayerPaint::Partial {
                            alpha,
                            fill: Fill::Image(color),
                        })
                    }
                };
                Ok(paint.map(|paint| Self { target, paint }))
            }
            Paint::Stencil {
                coverage,
                fill,
                placement,
            } => {
                validate_plane(coverage, &[1])?;
                if coverage.samples.iter().any(|&sample| sample > 1) {
                    return Err(SourceRasterError::Invalid(
                        "stencil coverage must be 0 or 1".into(),
                    ));
                }
                let target = Target::new(grid, *placement)?;
                Ok(
                    Scaler::new(&target, coverage, ScaleRule::Stencil)?.map(|alpha| Self {
                        target,
                        paint: LayerPaint::Partial {
                            alpha,
                            fill: Fill::Solid(*fill),
                        },
                    }),
                )
            }
        }
    }
}

fn validate_plane(plane: &Plane, channels: &[usize]) -> Result<()> {
    if !channels.contains(&plane.channels) || plane.width == 0 || plane.height == 0 {
        return Err(SourceRasterError::Invalid(
            "plane has no pixels or an unsupported layout".into(),
        ));
    }
    let expected = plane
        .width
        .checked_mul(plane.height)
        .and_then(|pixels| pixels.checked_mul(plane.channels));
    if expected != Some(plane.samples.len()) {
        return Err(SourceRasterError::Invalid(
            "plane samples do not match its size".into(),
        ));
    }
    Ok(())
}

fn pixel_color(values: &[u8], channels: usize, index: usize) -> [u8; 3] {
    if channels == 1 {
        let gray = values[index];
        [gray, gray, gray]
    } else {
        [
            values[index * 3],
            values[index * 3 + 1],
            values[index * 3 + 2],
        ]
    }
}

/// Where a plane lands: its whole integer rectangle in device pixels, and
/// the part of it inside the bitmap. Scaling covers the whole rectangle;
/// only the visible part is produced.
struct Target {
    /// Rectangle origin in device pixels (may be negative).
    left: i64,
    top: i64,
    width: usize,
    height: usize,
    /// Visible window, in rectangle-local coordinates.
    visible_x: std::ops::Range<usize>,
    visible_y: std::ops::Range<usize>,
}

impl Target {
    fn new(grid: &PageGrid, placement: Affine) -> Result<Self> {
        if !placement.iter().all(|value| value.is_finite()) {
            return Err(SourceRasterError::Invalid(
                "placement must be finite".into(),
            ));
        }
        let [a, b, c, d, e, f] = compose(grid.device, placement);
        // The top-down sample matrix of an image whose first row is its top row.
        let (scale_x, shear_y, shear_x, scale_y) = (a, b, -c, -d);
        let (origin_x, origin_y) = (c + e, d + f);
        if shear_y != 0.0 || shear_x != 0.0 || !(scale_x > 0.0 && scale_y > 0.0) {
            return Err(SourceRasterError::Unsupported(
                "image placement is not a positive axis-aligned scale",
            ));
        }
        if !(scale_x * scale_y).is_finite() || (scale_x * scale_y).abs() < MIN_DETERMINANT {
            return Err(SourceRasterError::Unsupported(
                "image placement is degenerate",
            ));
        }
        let edge = |value: f64| -> Result<i64> {
            let value = value.floor();
            if value.abs() > f64::from(i32::MAX) {
                return Err(SourceRasterError::TooLarge(
                    "image rectangle is unbounded".into(),
                ));
            }
            Ok(value as i64)
        };
        let (left, top) = (edge(origin_x)?, edge(origin_y)?);
        let right = edge(scale_x + origin_x)? + 1;
        let bottom = edge(scale_y + origin_y)? + 1;
        let (width, height) = ((right - left) as usize, (bottom - top) as usize);
        let visible = |origin: i64, length: usize, bitmap: usize| {
            let start = (-origin).clamp(0, length as i64) as usize;
            let end = (bitmap as i64 - origin).clamp(0, length as i64) as usize;
            start..end.max(start)
        };
        Ok(Self {
            left,
            top,
            width,
            height,
            visible_x: visible(left, width, grid.width),
            visible_y: visible(top, height, grid.height),
        })
    }

    fn visible_len(&self) -> usize {
        self.visible_x.len() * self.visible_y.len()
    }

    /// The visible rows, counted from the first, that fall in the page rows `band`.
    fn rows_within(&self, band: std::ops::Range<usize>) -> std::ops::Range<usize> {
        let first = self.top + self.visible_y.start as i64;
        let rows = self.visible_y.len() as i64;
        let start = (band.start as i64 - first).clamp(0, rows) as usize;
        let end = (band.end as i64 - first).clamp(0, rows) as usize;
        start..end.max(start)
    }

    /// The visible pixels in page coordinates.
    fn page_rect(&self) -> (std::ops::Range<i64>, std::ops::Range<i64>) {
        let shift = |origin: i64, visible: &std::ops::Range<usize>| {
            origin + visible.start as i64..origin + visible.end as i64
        };
        (
            shift(self.left, &self.visible_x),
            shift(self.top, &self.visible_y),
        )
    }

    fn covers(&self, width: usize, height: usize) -> bool {
        self.visible_x.len() == width && self.visible_y.len() == height
    }

    fn intersects(&self, other: &Self) -> bool {
        let ((x, y), (other_x, other_y)) = (self.page_rect(), other.page_rect());
        x.start < other_x.end
            && other_x.start < x.end
            && y.start < other_y.end
            && other_y.start < y.end
    }
}

/// A plane scaled to its whole target rectangle, produced a range of visible
/// rows at a time. Every visible row is the same bytes however the rows are
/// grouped.
struct Scaler<'p> {
    plane: &'p Plane,
    visible_width: usize,
    method: ScaleMethod,
}

enum ScaleMethod {
    Native {
        x: usize,
        y: usize,
    },
    /// Both axes shrink: whole source pixels per output pixel, zero phase,
    /// then the fixed-point divisor of the group's size.
    Average {
        rows: Vec<std::ops::Range<usize>>,
        columns: Vec<std::ops::Range<usize>>,
        numerator: u64,
    },
    /// Both axes grow, without interpolation, by at least four in an axis (or
    /// always, for stencil coverage): each source pixel fills its zero-phase run.
    Replicate {
        rows: Vec<usize>,
        columns: Vec<usize>,
        gain: u8,
    },
    /// Both axes grow otherwise: positions advance by repeated binary64
    /// addition from zero, each axis interpolates with the fused weighted
    /// sum, and each pass truncates to a byte, horizontally first.
    Bilinear {
        rows: Vec<(usize, usize, f64)>,
        columns: Vec<(usize, usize, f64)>,
    },
}

impl<'p> Scaler<'p> {
    /// How `plane` scales to the whole rectangle, or `None` when none of it
    /// is visible.
    fn new(target: &Target, plane: &'p Plane, rule: ScaleRule) -> Result<Option<Self>> {
        if target.visible_len() == 0 {
            return Ok(None);
        }
        let (source_width, source_height) = (plane.width, plane.height);
        let shrink = (target.width < source_width, target.height < source_height);
        let grow = (target.width >= source_width, target.height >= source_height);
        let method = match (shrink, grow, rule) {
            ((true, true), _, _) => {
                let rows = partition(source_height, target.height, &target.visible_y);
                let columns = partition(source_width, target.width, &target.visible_x);
                let extent = |groups: &[std::ops::Range<usize>]| {
                    let lengths = groups.iter().map(|group| group.len() as u64);
                    (
                        lengths.clone().min().unwrap_or(0),
                        lengths.max().unwrap_or(0),
                    )
                };
                let ((fewest_rows, most_rows), (fewest_columns, most_columns)) =
                    (extent(&rows), extent(&columns));
                if fewest_rows * fewest_columns == 0
                    || most_rows.saturating_mul(most_columns) > MAX_GROUP_PIXELS
                {
                    return Err(SourceRasterError::Unsupported(
                        "averaging group size is out of range",
                    ));
                }
                ScaleMethod::Average {
                    rows,
                    columns,
                    numerator: match rule {
                        ScaleRule::Image => FIXED_POINT_ONE,
                        ScaleRule::Stencil => 255 * FIXED_POINT_ONE,
                    },
                }
            }
            (_, (true, true), ScaleRule::Stencil) => ScaleMethod::Replicate {
                rows: runs(source_height, target.height, &target.visible_y),
                columns: runs(source_width, target.width, &target.visible_x),
                gain: 255,
            },
            (_, (true, true), ScaleRule::Image) => {
                let replicate = !plane.interpolate
                    && (target.width / source_width >= 4 || target.height / source_height >= 4);
                if replicate {
                    ScaleMethod::Replicate {
                        rows: runs(source_height, target.height, &target.visible_y),
                        columns: runs(source_width, target.width, &target.visible_x),
                        gain: 1,
                    }
                } else {
                    ScaleMethod::Bilinear {
                        rows: positions(source_height, target.height, &target.visible_y),
                        columns: positions(source_width, target.width, &target.visible_x),
                    }
                }
            }
            _ => {
                return Err(SourceRasterError::Unsupported(
                    "plane shrinks in one axis and grows in the other",
                ))
            }
        };
        Ok(Some(Self {
            plane,
            visible_width: target.visible_x.len(),
            method,
        }))
    }

    fn channels(&self) -> usize {
        self.plane.channels
    }

    /// The visible rows `rows` of the scaled plane into `output`, row-major,
    /// `channels` bytes per pixel.
    fn scale_rows(&self, rows: std::ops::Range<usize>, output: &mut Vec<u8>) {
        let plane = self.plane;
        let channels = plane.channels;
        let visible_width = self.visible_width;
        output.clear();
        output.resize(rows.len() * visible_width * channels, 0);
        match &self.method {
            ScaleMethod::Native { x, y } => {
                let stride = visible_width * channels;
                for (row, destination) in rows.zip(output.chunks_exact_mut(stride)) {
                    let start = ((y + row) * plane.width + x) * channels;
                    destination.copy_from_slice(&plane.samples[start..start + stride]);
                }
            }
            ScaleMethod::Average {
                rows: row_groups,
                columns,
                numerator,
            } => {
                let row_stride = plane.width * channels;
                if channels == 1 {
                    for (out_y, row_group) in row_groups[rows].iter().enumerate() {
                        let rh = row_group.len() as u64;
                        let out_row =
                            &mut output[out_y * visible_width..(out_y + 1) * visible_width];
                        let mut cached_cw = 0usize;
                        let mut cached_div = 0u64;
                        for (out_x, column_group) in columns.iter().enumerate() {
                            let cw = column_group.len();
                            if cw != cached_cw {
                                cached_cw = cw;
                                cached_div = numerator / (rh * cw as u64);
                            }
                            let c_start = column_group.start;
                            let c_end = column_group.end;
                            let mut sum = 0u32;
                            for source_y in row_group.clone() {
                                let row = &plane.samples[source_y * row_stride + c_start
                                    ..source_y * row_stride + c_end];
                                for &sample in row {
                                    sum += u32::from(sample);
                                }
                            }
                            out_row[out_x] = ((u64::from(sum) * cached_div) >> 23) as u8;
                        }
                    }
                } else if channels == 3 {
                    for (out_y, row_group) in row_groups[rows].iter().enumerate() {
                        let rh = row_group.len() as u64;
                        let out_row =
                            &mut output[out_y * visible_width * 3..(out_y + 1) * visible_width * 3];
                        let mut cached_cw = 0usize;
                        let mut cached_div = 0u64;
                        for (out_x, column_group) in columns.iter().enumerate() {
                            let cw = column_group.len();
                            if cw != cached_cw {
                                cached_cw = cw;
                                cached_div = numerator / (rh * cw as u64);
                            }
                            let c_start = column_group.start * 3;
                            let c_end = column_group.end * 3;
                            let (mut s0, mut s1, mut s2) = (0u32, 0u32, 0u32);
                            for source_y in row_group.clone() {
                                let row = &plane.samples[source_y * row_stride + c_start
                                    ..source_y * row_stride + c_end];
                                for px in row.chunks_exact(3) {
                                    s0 += u32::from(px[0]);
                                    s1 += u32::from(px[1]);
                                    s2 += u32::from(px[2]);
                                }
                            }
                            let base = out_x * 3;
                            out_row[base] = ((u64::from(s0) * cached_div) >> 23) as u8;
                            out_row[base + 1] = ((u64::from(s1) * cached_div) >> 23) as u8;
                            out_row[base + 2] = ((u64::from(s2) * cached_div) >> 23) as u8;
                        }
                    }
                } else {
                    let mut sums = vec![0u64; channels];
                    for (out_y, row_group) in row_groups[rows].iter().enumerate() {
                        for (out_x, column_group) in columns.iter().enumerate() {
                            let count = (row_group.len() * column_group.len()) as u64;
                            sums.fill(0);
                            for source_y in row_group.clone() {
                                let row = &plane.samples[source_y * row_stride..];
                                for source_x in column_group.clone() {
                                    for channel in 0..channels {
                                        sums[channel] +=
                                            u64::from(row[source_x * channels + channel]);
                                    }
                                }
                            }
                            let divisor = numerator / count;
                            let base = (out_y * visible_width + out_x) * channels;
                            for channel in 0..channels {
                                output[base + channel] =
                                    ((sums[channel] * divisor) / FIXED_POINT_ONE) as u8;
                            }
                        }
                    }
                }
            }
            ScaleMethod::Replicate {
                rows: sources,
                columns,
                gain,
            } => {
                let row_stride = plane.width * channels;
                if channels == 1 {
                    let gain = *gain;
                    for (out_y, &source_y) in sources[rows].iter().enumerate() {
                        let row =
                            &plane.samples[source_y * row_stride..(source_y + 1) * row_stride];
                        let out_row =
                            &mut output[out_y * visible_width..(out_y + 1) * visible_width];
                        if gain == 1 {
                            for (dst, &source_x) in out_row.iter_mut().zip(columns.iter()) {
                                *dst = row[source_x];
                            }
                        } else {
                            for (dst, &source_x) in out_row.iter_mut().zip(columns.iter()) {
                                *dst = row[source_x] * gain;
                            }
                        }
                    }
                } else if channels == 3 {
                    let gain = *gain;
                    for (out_y, &source_y) in sources[rows].iter().enumerate() {
                        let row =
                            &plane.samples[source_y * row_stride..(source_y + 1) * row_stride];
                        let out_row =
                            &mut output[out_y * visible_width * 3..(out_y + 1) * visible_width * 3];
                        if gain == 1 {
                            for (dst, &source_x) in out_row.chunks_exact_mut(3).zip(columns.iter())
                            {
                                let src = source_x * 3;
                                dst[0] = row[src];
                                dst[1] = row[src + 1];
                                dst[2] = row[src + 2];
                            }
                        } else {
                            for (dst, &source_x) in out_row.chunks_exact_mut(3).zip(columns.iter())
                            {
                                let src = source_x * 3;
                                dst[0] = row[src] * gain;
                                dst[1] = row[src + 1] * gain;
                                dst[2] = row[src + 2] * gain;
                            }
                        }
                    }
                } else {
                    for (out_y, &source_y) in sources[rows].iter().enumerate() {
                        let row = &plane.samples[source_y * row_stride..];
                        for (out_x, &source_x) in columns.iter().enumerate() {
                            let base = (out_y * visible_width + out_x) * channels;
                            for channel in 0..channels {
                                output[base + channel] = row[source_x * channels + channel] * gain;
                            }
                        }
                    }
                }
            }
            ScaleMethod::Bilinear {
                rows: positions,
                columns,
            } => {
                let row_bytes = visible_width * channels;
                let src_stride = plane.width * channels;
                let identity_cols = columns.len() == plane.width
                    && columns
                        .iter()
                        .enumerate()
                        .all(|(i, &(idx, _, frac))| idx == i && frac == 0.0);
                let expand = |source_y: usize, into: &mut Vec<u8>| {
                    into.clear();
                    let row = &plane.samples[source_y * src_stride..(source_y + 1) * src_stride];
                    if identity_cols {
                        into.extend_from_slice(row);
                        return;
                    }
                    into.reserve(row_bytes);
                    if channels == 1 {
                        for &(index, next, fraction) in columns {
                            into.push(weighted_fast(row[index], row[next], fraction));
                        }
                    } else if channels == 3 {
                        for &(index, next, fraction) in columns {
                            if fraction == 0.0 {
                                let i3 = index * 3;
                                into.extend_from_slice(&row[i3..i3 + 3]);
                            } else {
                                let i3 = index * 3;
                                let n3 = next * 3;
                                let (omf, omf_hi, omf_lo) = split_omf(fraction);
                                into.push(weighted_split(
                                    row[i3], row[n3], omf, omf_hi, omf_lo, fraction,
                                ));
                                into.push(weighted_split(
                                    row[i3 + 1],
                                    row[n3 + 1],
                                    omf,
                                    omf_hi,
                                    omf_lo,
                                    fraction,
                                ));
                                into.push(weighted_split(
                                    row[i3 + 2],
                                    row[n3 + 2],
                                    omf,
                                    omf_hi,
                                    omf_lo,
                                    fraction,
                                ));
                            }
                        }
                    } else {
                        for &(index, next, fraction) in columns {
                            for channel in 0..channels {
                                into.push(weighted_fast(
                                    row[index * channels + channel],
                                    row[next * channels + channel],
                                    fraction,
                                ));
                            }
                        }
                    }
                };
                let (mut upper, mut lower) =
                    (Vec::with_capacity(row_bytes), Vec::with_capacity(row_bytes));
                let (mut upper_row, mut lower_row) = (usize::MAX, usize::MAX);
                for (out_y, &(index, next, fraction)) in positions[rows].iter().enumerate() {
                    if upper_row != index {
                        if lower_row == index {
                            std::mem::swap(&mut upper, &mut lower);
                            lower_row = usize::MAX;
                        } else {
                            expand(index, &mut upper);
                        }
                        upper_row = index;
                    }
                    let base = out_y * row_bytes;
                    if fraction == 0.0 {
                        output[base..base + row_bytes].copy_from_slice(&upper);
                        continue;
                    }
                    if lower_row != next {
                        expand(next, &mut lower);
                        lower_row = next;
                    }
                    let (omf, omf_hi, omf_lo) = split_omf(fraction);
                    let dst = &mut output[base..base + row_bytes];
                    for ((d, &u), &l) in dst.iter_mut().zip(&upper).zip(&lower) {
                        *d = weighted_split(u, l, omf, omf_hi, omf_lo, fraction);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScaleRule {
    Image,
    Stencil,
}

/// `content` applied first, then `device`.
fn compose(device: Affine, content: Affine) -> Affine {
    let [da, db, dc, dd, de, df] = device;
    let [ca, cb, cc, cd, ce, cf] = content;
    [
        da * ca + dc * cb,
        db * ca + dd * cb,
        da * cc + dc * cd,
        db * cc + dd * cd,
        da * ce + dc * cf + de,
        db * ce + dd * cf + df,
    ]
}

/// The source pixels averaged into each visible output index: the half-open
/// range `[floor(i * source / target), floor((i + 1) * source / target))`.
fn partition(
    source: usize,
    target: usize,
    visible: &std::ops::Range<usize>,
) -> Vec<std::ops::Range<usize>> {
    let bound = |index: usize| ((index as u128 * source as u128) / target as u128) as usize;
    visible
        .clone()
        .map(|index| bound(index)..bound(index + 1))
        .collect()
}

/// The source pixel each visible output index replicates: source pixel `k`
/// fills `[floor(k * target / source), floor((k + 1) * target / source))`.
fn runs(source: usize, target: usize, visible: &std::ops::Range<usize>) -> Vec<usize> {
    let start = |pixel: usize| ((pixel as u128 * target as u128) / source as u128) as usize;
    let mut sources = Vec::with_capacity(visible.len());
    let mut pixel = 0;
    for index in visible.clone() {
        while pixel + 1 < source && start(pixel + 1) <= index {
            pixel += 1;
        }
        sources.push(pixel);
    }
    sources
}

/// The interpolation endpoints and fraction of each visible output index.
/// Every position is the running binary64 sum of the step from zero, so the
/// recurrence runs over all indices before the visible window.
fn positions(
    source: usize,
    target: usize,
    visible: &std::ops::Range<usize>,
) -> Vec<(usize, usize, f64)> {
    let step = source as f64 / target as f64;
    let last = source - 1;
    let mut position = 0.0f64;
    let mut sampled = Vec::with_capacity(visible.len());
    for index in 0..visible.end {
        if index >= visible.start {
            let whole = position.floor();
            let pixel = (whole as usize).min(last);
            sampled.push((pixel, (pixel + 1).min(last), position - whole));
        }
        position += step;
    }
    sampled
}

/// Splits `1.0 - fraction` into `omf_hi + omf_lo` where `omf_hi` has at most
/// 45 mantissa bits so `f64::from(u8) * omf_hi` and `f64::from(u8) * omf_lo`
/// are both exact IEEE-754 products with zero rounding error.
#[inline(always)]
fn split_omf(fraction: f64) -> (f64, f64, f64) {
    let omf = 1.0 - fraction;
    let omf_hi = f64::from_bits(omf.to_bits() & !0xff_u64);
    let omf_lo = omf - omf_hi;
    (omf, omf_hi, omf_lo)
}

#[inline(always)]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let v = s - a;
    let e = (a - (s - v)) + (b - v);
    (s, e)
}

/// Bit-identical to `f64::from(first).mul_add(1.0 - fraction, f64::from(second) * fraction) as u8`,
/// avoiding `wasm32`'s software `libm::fma` call on every pixel.
#[inline(always)]
fn weighted_split(first: u8, second: u8, omf: f64, omf_hi: f64, omf_lo: f64, fraction: f64) -> u8 {
    if fraction == 0.0 {
        return first;
    }
    let u = f64::from(first);
    let b = f64::from(second) * fraction;
    let sum = u * omf + b;
    let trunc = sum.trunc();
    let frac = sum - trunc;
    if frac > 1e-11 && frac < (1.0 - 1e-11) {
        return trunc as u8;
    }
    // Near an integer boundary `k`: compute exact residual `R - k` using the
    // exact decomposition `u * omf = (u * omf_hi) + (u * omf_lo)` and round
    // `k + residual` with IEEE-754 round-to-nearest-even, matching `mul_add`.
    let k = if frac >= 0.5 { trunc + 1.0 } else { trunc };
    let p_hi = u * omf_hi;
    let p_lo = u * omf_lo;
    let (s, e) = two_sum(p_hi, b);
    let (t1, t2) = two_sum(s - k, p_lo);
    let (u1, u2) = two_sum(t1, e);
    let residual = u1 + (u2 + t2);
    // Double rounding can only occur if `residual` sits within 1e-22 of the
    // midpoint `-0.5 * ulp_below(k)`; fall back to `mul_add` only in that band.
    let half_ulp = if k > 0.0 {
        (k - f64::from_bits(k.to_bits() - 1)) * 0.5
    } else {
        0.0
    };
    if (residual + half_ulp).abs() > 1e-22 {
        (k + residual) as u8
    } else {
        u.mul_add(omf, b) as u8
    }
}

#[inline(always)]
fn weighted_fast(first: u8, second: u8, fraction: f64) -> u8 {
    if fraction == 0.0 {
        return first;
    }
    let (omf, omf_hi, omf_lo) = split_omf(fraction);
    weighted_split(first, second, omf, omf_hi, omf_lo, fraction)
}

#[cfg(test)]
fn weighted_reference(first: u8, second: u8, fraction: f64) -> u8 {
    let value = f64::from(first).mul_add(1.0 - fraction, f64::from(second) * fraction);
    value as u8
}

/// One band of page rows while painting: untouched pixels are transparent
/// paper, an opaque paint makes them opaque, and one partial paint over paper
/// keeps its color and coverage until the band is flattened.
struct Band {
    width: usize,
    /// The band's first page row.
    top: usize,
    color: Vec<u8>,
    /// 0 untouched paper, 255 opaque, otherwise a partial paint's coverage.
    alpha: Vec<u8>,
}

impl Band {
    /// Paints visible rows `rows` of `target` from `values`, scaled rows of
    /// those rows only.
    fn paint_opaque(
        &mut self,
        target: &Target,
        rows: std::ops::Range<usize>,
        values: &[u8],
        channels: usize,
    ) {
        let visible_width = target.visible_x.len();
        let x_offset = (target.left + target.visible_x.start as i64) as usize;
        let first_band_y =
            (target.top + (target.visible_y.start + rows.start) as i64) as usize - self.top;
        let row_count = rows.len();
        if visible_width == self.width && x_offset == 0 {
            let start_px = first_band_y * self.width;
            let end_px = start_px + row_count * self.width;
            self.alpha[start_px..end_px].fill(255);
            if channels == 3 {
                self.color[start_px * 3..end_px * 3]
                    .copy_from_slice(&values[..row_count * self.width * 3]);
            } else {
                let dst = &mut self.color[start_px * 3..end_px * 3];
                for (px, &gray) in dst
                    .chunks_exact_mut(3)
                    .zip(&values[..row_count * self.width])
                {
                    px[0] = gray;
                    px[1] = gray;
                    px[2] = gray;
                }
            }
            return;
        }
        for y in 0..row_count {
            let band_row_px = (first_band_y + y) * self.width + x_offset;
            self.alpha[band_row_px..band_row_px + visible_width].fill(255);
            if channels == 3 {
                let src = y * visible_width * 3;
                self.color[band_row_px * 3..(band_row_px + visible_width) * 3]
                    .copy_from_slice(&values[src..src + visible_width * 3]);
            } else {
                let src = y * visible_width;
                let dst = &mut self.color[band_row_px * 3..(band_row_px + visible_width) * 3];
                for (px, &gray) in dst
                    .chunks_exact_mut(3)
                    .zip(&values[src..src + visible_width])
                {
                    px[0] = gray;
                    px[1] = gray;
                    px[2] = gray;
                }
            }
        }
    }

    fn paint_masked(
        &mut self,
        target: &Target,
        rows: std::ops::Range<usize>,
        alpha: &[u8],
        color: impl Fn(usize) -> [u8; 3],
    ) -> Result<()> {
        let visible_width = target.visible_x.len();
        let x_offset = (target.left + target.visible_x.start as i64) as usize;
        let first_band_y =
            (target.top + (target.visible_y.start + rows.start) as i64) as usize - self.top;
        for y in 0..rows.len() {
            let src_row_base = y * visible_width;
            let dst_row_base = (first_band_y + y) * self.width + x_offset;
            let alpha_row = &alpha[src_row_base..src_row_base + visible_width];
            let band_alpha = &mut self.alpha[dst_row_base..dst_row_base + visible_width];
            let band_color = &mut self.color[dst_row_base * 3..(dst_row_base + visible_width) * 3];
            for x in 0..visible_width {
                let coverage = alpha_row[x];
                if coverage == 0 {
                    continue;
                }
                let foreground = color(src_row_base + x);
                let c = x * 3;
                match band_alpha[x] {
                    0 => {
                        band_color[c] = foreground[0];
                        band_color[c + 1] = foreground[1];
                        band_color[c + 2] = foreground[2];
                        band_alpha[x] = coverage;
                    }
                    255 => {
                        if coverage == 255 {
                            band_color[c] = foreground[0];
                            band_color[c + 1] = foreground[1];
                            band_color[c + 2] = foreground[2];
                        } else {
                            let cov = u32::from(coverage);
                            let inv = 255 - cov;
                            band_color[c] = ((inv * u32::from(band_color[c])
                                + cov * u32::from(foreground[0]))
                                / 255) as u8;
                            band_color[c + 1] = ((inv * u32::from(band_color[c + 1])
                                + cov * u32::from(foreground[1]))
                                / 255) as u8;
                            band_color[c + 2] = ((inv * u32::from(band_color[c + 2])
                                + cov * u32::from(foreground[2]))
                                / 255) as u8;
                        }
                    }
                    _ => {
                        return Err(SourceRasterError::Unsupported("partial paints overlap"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The band over white paper: opaque pixels as painted, untouched paper
    /// white, and a partial paint flattened with the page-end rule.
    fn flatten(&mut self) {
        debug_assert_eq!(self.alpha.len() * 3, self.color.len());
        for (pixel, &coverage) in self.alpha.iter().enumerate() {
            if coverage == 0 || coverage == 255 {
                continue;
            }
            let coverage = u32::from(coverage);
            for channel in &mut self.color[pixel * 3..pixel * 3 + 3] {
                let blended = (255 - coverage) * 255 + coverage * u32::from(*channel);
                *channel = ((blended + blended / 256 + 128) / 256) as u8;
            }
        }
    }
}

/// Every measured `pdftoppm` vector reproduced byte for byte. Each fixture
/// holds a tiny page's decoded source planes, painting order and placements,
/// and the PPM the bundled Poppler 26.02.0 `pdftoppm` (macOS ARM64) rendered
/// for it; the raster must equal that PPM exactly.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::{fs, path::Path};

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../scan-cleanup/tests/fixtures/source-raster"
    );

    fn numbers(value: &Value) -> Vec<f64> {
        value
            .as_array()
            .expect("number array")
            .iter()
            .map(|number| number.as_f64().expect("number"))
            .collect()
    }

    fn affine(value: &Value) -> Affine {
        numbers(value).try_into().expect("six-tuple")
    }

    fn plane(directory: &Path, layer: &Value, samples_key: &str, channels: usize) -> Plane {
        Plane {
            width: layer["width"].as_u64().unwrap() as usize,
            height: layer["height"].as_u64().unwrap() as usize,
            channels,
            samples: fs::read(directory.join(layer[samples_key].as_str().unwrap())).unwrap(),
            interpolate: layer["interpolate"].as_bool().unwrap(),
        }
    }

    fn channels(layer: &Value) -> usize {
        if layer["color_space"] == "DeviceRGB" {
            3
        } else {
            1
        }
    }

    fn ppm_pixels(bytes: &[u8]) -> (usize, usize, &[u8]) {
        // "P6\n<width> <height>\n255\n" followed by RGB bytes.
        let mut fields = Vec::new();
        let mut start = 0;
        let mut index = 0;
        while fields.len() < 4 {
            if bytes[index].is_ascii_whitespace() {
                if index > start {
                    fields.push(
                        std::str::from_utf8(&bytes[start..index])
                            .unwrap()
                            .to_owned(),
                    );
                }
                start = index + 1;
            }
            index += 1;
        }
        assert_eq!(fields[0], "P6");
        assert_eq!(fields[3], "255");
        (
            fields[1].parse().unwrap(),
            fields[2].parse().unwrap(),
            &bytes[index..],
        )
    }

    fn render(directory: &Path) -> (Vec<u8>, usize, usize, Affine, Value) {
        let vector: Value =
            serde_json::from_slice(&fs::read(directory.join("vector.json")).unwrap()).unwrap();
        let flags: Vec<&str> = vector["command_flags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|flag| flag.as_str().unwrap())
            .collect();
        let rect = numbers(if flags.contains(&"-cropbox") {
            &vector["cropbox"]
        } else {
            &vector["mediabox"]
        });
        let page = PageBox {
            rect: rect.try_into().unwrap(),
            rotation: vector["rotation"].as_u64().unwrap() as u16,
        };
        let resolution = match vector["scale_to"].as_u64() {
            Some(pixels) => Resolution::ScaleTo(pixels as u32),
            None => Resolution::Dpi(vector["requested_dpi"].as_f64().unwrap()),
        };
        let slice = vector["requested_region"].as_array().map(|region| {
            let value = |index: usize| region[index].as_u64().unwrap() as u32;
            Slice {
                x: value(0),
                y: value(1),
                width: value(2),
                height: value(3),
            }
        });
        let grid = page_grid(page, resolution, slice).unwrap();
        let paints: Vec<Paint> = vector["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|layer| {
                let placement = affine(&layer["content_ctm"]);
                if layer["image_mask"].as_bool().unwrap() {
                    let fill = numbers(&layer["fill_rgb"]);
                    Paint::Stencil {
                        coverage: plane(directory, layer, "decoded_coverage", 1),
                        fill: [fill[0] as u8, fill[1] as u8, fill[2] as u8],
                        placement,
                    }
                } else {
                    Paint::Image {
                        image: plane(directory, layer, "decoded_samples", channels(layer)),
                        soft_mask: layer
                            .get("soft_mask")
                            .map(|mask| plane(directory, mask, "decoded_samples", 1)),
                        placement,
                    }
                }
            })
            .collect();
        let raster = rasterize(&grid, &paints, 1 << 20).unwrap();
        (raster, grid.width, grid.height, grid.device, vector)
    }

    fn noise(width: usize, height: usize, channels: usize, seed: u32, map: fn(u32) -> u8) -> Plane {
        let mut state = seed;
        let samples = (0..width * height * channels)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                map(state)
            })
            .collect();
        Plane {
            width,
            height,
            channels,
            samples,
            interpolate: false,
        }
    }

    /// The device rectangle `[left, top, width, height]` as a placement on a
    /// grid whose device transform is `[1, 0, 0, -1, 0, page height]`.
    fn rect(page_height: usize, [left, top, width, height]: [f64; 4]) -> Affine {
        [
            width,
            0.0,
            0.0,
            height,
            left,
            page_height as f64 - top - height,
        ]
    }

    #[test]
    fn native_window_checks_the_uncropped_image_before_copying_samples() {
        let grid = PageGrid {
            page_rect: [10.0, 20.0, 14.0, 22.0],
            width: 4,
            height: 2,
            device: [1.0, 0.0, 0.0, -1.0, -10.0, 22.0],
        };
        let window =
            |w: u32, h: u32| grid.native_window([w.into(), 0.0, 0.0, h.into(), 0.0, 0.0], w, h);
        assert_eq!(window(8192, 4096), Some((10, 4074)));
        assert_eq!(window(8192, 4097), None);
        assert_eq!(window(32769, 100), None);
        assert_eq!(window(13, 22), None);
    }

    #[test]
    fn cleanup_can_copy_a_600_dpi_letter_scan_beyond_the_ocr_canvas_limit() {
        let page = PageBox {
            rect: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
        };
        let grid = page_grid(page, Resolution::Dpi(600.0), None).unwrap();
        let placement = [612.0, 0.0, 0.0, 792.0, 0.0, 0.0];
        assert_eq!(grid.native_window(placement, 5100, 6600), None);
        assert_eq!(grid.aligned_window(placement, 5100, 6600), Some((0, 0)));
    }

    #[test]
    fn aligned_samples_follow_the_visible_grid_and_both_image_edges() {
        let page = PageBox {
            rect: [10.25, 20.5, 14.25, 22.5],
            rotation: 0,
        };
        let grid = page_grid(page, Resolution::Dpi(72.0), None).unwrap();
        let window = |x, width| grid.aligned_window([width, 0.0, 0.0, 2.0, x, 20.5], 4, 2);
        assert_eq!(window(10.25, 4.0), Some((0, 0)));
        assert_eq!(window(10.75, 4.0), None);
        assert_eq!(window(10.25, 3.5), None);
        let rotated = page_grid(
            PageBox {
                rotation: 90,
                ..page
            },
            Resolution::Dpi(72.0),
            None,
        )
        .unwrap();
        assert_eq!(
            rotated.aligned_window([4.0, 0.0, 0.0, 2.0, 10.25, 20.5], 4, 2),
            None
        );
        assert_eq!(
            rotated.aligned_window([0.0, 2.0, -4.0, 0.0, 14.25, 20.5], 2, 4),
            Some((0, 0))
        );
    }

    #[test]
    fn rows_are_the_same_bytes_whatever_the_band_height() {
        let (width, height) = (301, 389);
        let grid = PageGrid {
            page_rect: [0.0, 0.0, width as f64, height as f64],
            width,
            height,
            device: [1.0, 0.0, 0.0, -1.0, 0.0, height as f64],
        };
        let byte = |state: u32| state as u8;
        let bit = |state: u32| (state & 1) as u8;
        let paints = vec![
            // Averaged down, partly off the page.
            Paint::Image {
                image: noise(613, 401, 3, 1, byte),
                placement: rect(height, [-9.5, -7.25, 290.0, 180.5]),
                soft_mask: None,
            },
            // Interpolated up, straddling band edges.
            Paint::Image {
                image: noise(97, 113, 1, 2, byte),
                placement: rect(height, [40.0, 120.5, 211.0, 250.0]),
                soft_mask: None,
            },
            // Replicated up through a one-bit soft mask over opaque paint.
            Paint::Image {
                image: noise(23, 31, 3, 3, byte),
                soft_mask: Some(noise(23, 31, 1, 4, |state| 255 * (state & 1) as u8)),
                placement: rect(height, [10.0, 60.0, 150.0, 200.0]),
            },
            // Averaged stencil coverage over paper and paint.
            Paint::Stencil {
                coverage: noise(500, 260, 1, 5, bit),
                fill: [200, 30, 90],
                placement: rect(height, [150.0, 250.0, 190.0, 160.0]),
            },
        ];
        let raster = Raster::prepare(&grid, &paints, 1 << 20).unwrap();
        let rows = |band_rows| {
            let mut rows = Vec::new();
            raster
                .write_bands(band_rows, |band| {
                    rows.extend_from_slice(band);
                    Ok::<_, SourceRasterError>(())
                })
                .unwrap();
            rows
        };
        let whole = rows(height);
        assert_eq!(whole.len(), width * height * 3);
        assert!(whole.chunks(3).any(|pixel| pixel != [255, 255, 255]));
        for band_rows in [1, 3, BAND_ROWS] {
            assert!(rows(band_rows) == whole, "{band_rows}-row bands differ");
        }
        assert!(rasterize(&grid, &paints, 1 << 20).unwrap() == whole);
    }

    #[test]
    fn a_failing_page_writes_no_rows_and_reports_its_first_failure() {
        let (width, height) = (40, 300);
        let grid = PageGrid {
            page_rect: [0.0, 0.0, width as f64, height as f64],
            width,
            height,
            device: [1.0, 0.0, 0.0, -1.0, 0.0, height as f64],
        };
        // Averaged coverage is partial, and the two stencils meet only on the
        // page's last rows, below the first band.
        let stencil = |top: f64| Paint::Stencil {
            coverage: noise(80, 80, 1, 9, |state| (state & 1) as u8),
            fill: [0, 0, 0],
            placement: rect(height, [0.0, top, 40.0, 40.0]),
        };
        let invalid = Paint::Stencil {
            coverage: noise(4, 4, 1, 10, |_| 2),
            fill: [0, 0, 0],
            placement: rect(height, [0.0, 0.0, 4.0, 4.0]),
        };
        let overlapping = [stencil(250.0), stencil(260.0), invalid.clone()];
        assert_eq!(
            Raster::prepare(&grid, &overlapping, 1 << 20).err(),
            Some(SourceRasterError::Unsupported("partial paints overlap"))
        );
        let apart = [stencil(0.0), stencil(260.0), invalid];
        assert_eq!(
            Raster::prepare(&grid, &apart, 1 << 20).err(),
            Some(SourceRasterError::Invalid(
                "stencil coverage must be 0 or 1".into()
            ))
        );
    }

    #[test]
    fn every_measured_vector_reproduces_pdftoppm_exactly() {
        let mut directories: Vec<_> = fs::read_dir(FIXTURES)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        directories.sort();
        assert_eq!(directories.len(), 64, "the measured vector set");
        let mut failures = Vec::new();
        for directory in &directories {
            let name = directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let (raster, width, height, device, vector) = render(directory);
            let expected_device = affine(&vector["geometry"]["page_ctm"]);
            let expected = fs::read(directory.join("expected.ppm")).unwrap();
            let (expected_width, expected_height, expected_pixels) = ppm_pixels(&expected);
            if (width, height) != (expected_width, expected_height) {
                failures.push(format!(
                    "{name}: {width}x{height}, expected {expected_width}x{expected_height}"
                ));
                continue;
            }
            // The device transform is compared bit for bit: its rounding decides edges.
            if device.map(f64::to_bits) != expected_device.map(f64::to_bits) {
                failures.push(format!(
                    "{name}: device {device:?}, expected {expected_device:?}"
                ));
            }
            if let Some(first) = raster
                .iter()
                .zip(expected_pixels)
                .position(|(actual, expected)| actual != expected)
            {
                let pixel = first / 3;
                failures.push(format!(
                    "{name}: pixel ({}, {}) channel {} is {}, expected {}",
                    pixel % width,
                    pixel / width,
                    first % 3,
                    raster[first],
                    expected_pixels[first],
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} vectors differ:\n{}",
            failures.len(),
            directories.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn weighted_fast_is_bit_identical_to_fma_reference() {
        let fractions = [
            0.0,
            f64::MIN_POSITIVE,
            1e-12,
            1.0 / 3.0,
            2.0 / 3.0,
            1.0 / 7.0,
            3.0 / 7.0,
            0.25,
            0.5,
            f64::from_bits(0.5_f64.to_bits() - 1),
            f64::from_bits(0.5_f64.to_bits() + 1),
            1102.0 / 1653.0,
            (1102.0_f64 / 1653.0 * 2.0).fract(),
            787.0 / 1180.0,
            0.999_999_999_999,
            f64::from_bits(1.0_f64.to_bits() - 1),
        ];
        for &fraction in &fractions {
            let (omf, omf_hi, omf_lo) = split_omf(fraction);
            for first in 0u8..=255 {
                for second in 0u8..=255 {
                    let actual = weighted_split(first, second, omf, omf_hi, omf_lo, fraction);
                    let expected = weighted_reference(first, second, fraction);
                    assert_eq!(
                        actual, expected,
                        "mismatch for first={first} second={second} fraction={fraction:.17}"
                    );
                }
            }
        }
    }
}
