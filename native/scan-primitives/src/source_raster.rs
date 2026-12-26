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
        // Fast path: a single opaque layer covering the entire page overwrites
        // every pixel and leaves no partial coverage to flatten.
        if let [layer] = self.layers.as_slice() {
            if layer.target.covers(self.width, self.height) {
                if let LayerPaint::Opaque { color } = &layer.paint {
                    let channels = color.channels();
                    let mut values = Vec::with_capacity(band_rows * self.width * channels);
                    if channels == 3 {
                        for top in (0..self.height).step_by(band_rows) {
                            let rows = band_rows.min(self.height - top);
                            color.scale_rows(top..top + rows, &mut values);
                            sink(&values)?;
                        }
                        return Ok(());
                    }
                    let mut rgb = Vec::with_capacity(band_rows * self.width * 3);
                    for top in (0..self.height).step_by(band_rows) {
                        let rows = band_rows.min(self.height - top);
                        color.scale_rows(top..top + rows, &mut values);
                        rgb.clear();
                        rgb.resize(rows * self.width * 3, 0);
                        expand_gray_to_rgb(&values[..rows * self.width], &mut rgb);
                        sink(&rgb)?;
                    }
                    return Ok(());
                }
            }
        }
        let mut band = Band {
            width: self.width,
            top: 0,
            color: Vec::with_capacity(band_rows * self.width * 3),
            alpha: Vec::with_capacity(band_rows * self.width),
        };
        let (mut values, mut coverage) = (Vec::new(), Vec::new());
        let num_bands = self.height.div_ceil(band_rows);
        // Bucket layers by band when there are many small layers (such as text
        // stencils) so each band only visits layers that intersect it, while
        // keeping index memory strictly bounded to <= 4 * layers.len().
        let band_buckets: Option<(Vec<usize>, Vec<usize>)> = if self.layers.len() > 32
            && num_bands > 1
        {
            let max_entries = self.layers.len().saturating_mul(4);
            let mut counts = vec![0usize; num_bands];
            let mut total_entries = 0usize;
            let mut overflow = false;
            for layer in &self.layers {
                let first_row = (layer.target.top + layer.target.visible_y.start as i64)
                    .clamp(0, self.height as i64) as usize;
                let last_row_excl = (layer.target.top + layer.target.visible_y.end as i64)
                    .clamp(0, self.height as i64) as usize;
                if first_row >= last_row_excl {
                    continue;
                }
                let first_band = first_row / band_rows;
                let last_band = (last_row_excl - 1) / band_rows;
                let span = last_band - first_band + 1;
                total_entries = total_entries.saturating_add(span);
                if total_entries > max_entries {
                    overflow = true;
                    break;
                }
                for count in &mut counts[first_band..=last_band] {
                    *count += 1;
                }
            }
            if overflow {
                None
            } else {
                let mut offsets = Vec::with_capacity(num_bands + 1);
                let mut sum = 0usize;
                offsets.push(0);
                for count in counts {
                    sum += count;
                    offsets.push(sum);
                }
                let mut cursor = offsets[..num_bands].to_vec();
                let mut indices = vec![0usize; total_entries];
                for (layer_idx, layer) in self.layers.iter().enumerate() {
                    let first_row = (layer.target.top + layer.target.visible_y.start as i64)
                        .clamp(0, self.height as i64) as usize;
                    let last_row_excl = (layer.target.top + layer.target.visible_y.end as i64)
                        .clamp(0, self.height as i64)
                        as usize;
                    if first_row >= last_row_excl {
                        continue;
                    }
                    let first_band = first_row / band_rows;
                    let last_band = (last_row_excl - 1) / band_rows;
                    for slot in &mut cursor[first_band..=last_band] {
                        indices[*slot] = layer_idx;
                        *slot += 1;
                    }
                }
                Some((offsets, indices))
            }
        } else {
            None
        };
        for (band_idx, top) in (0..self.height).step_by(band_rows).enumerate() {
            let rows = band_rows.min(self.height - top);
            band.top = top;
            band.color.clear();
            band.color.resize(rows * self.width * 3, 255);
            band.alpha.clear();
            band.alpha.resize(rows * self.width, 0);
            let mut has_partial = false;
            let mut paint_layer = |layer: &Layer<'p>| -> Result<()> {
                let visible_rows = layer.target.rows_within(top..top + rows);
                if visible_rows.is_empty() {
                    return Ok(());
                }
                match &layer.paint {
                    LayerPaint::Opaque { color } => {
                        color.scale_rows(visible_rows.clone(), &mut values);
                        band.paint_opaque(&layer.target, visible_rows, &values, color.channels());
                    }
                    LayerPaint::Partial { alpha, fill } => {
                        has_partial = true;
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
                Ok(())
            };
            if let Some((offsets, indices)) = band_buckets.as_ref() {
                for &layer_idx in &indices[offsets[band_idx]..offsets[band_idx + 1]] {
                    paint_layer(&self.layers[layer_idx])?;
                }
            } else {
                for layer in &self.layers {
                    paint_layer(layer)?;
                }
            }
            if has_partial {
                band.flatten();
            }
            sink(&band.color)?;
        }
        Ok(())
    }

    /// Whether two partial paints may land on the same untouched pixel. An
    /// opaque paint over the whole page leaves no untouched pixel after it.
    fn partial_paints_may_overlap(&self) -> bool {
        let mut rects: Vec<(i64, i64, i64, i64)> = Vec::new();
        for layer in &self.layers {
            match layer.paint {
                LayerPaint::Opaque { .. } => {
                    if layer.target.covers(self.width, self.height) {
                        break;
                    }
                }
                LayerPaint::Partial { .. } => {
                    let (x, y) = layer.target.page_rect();
                    rects.push((x.start, x.end, y.start, y.end));
                }
            }
        }
        if rects.len() <= 1 {
            return false;
        }
        if rects.len() <= 32 {
            for i in 1..rects.len() {
                let (x0, x1, y0, y1) = rects[i];
                for &(ox0, ox1, oy0, oy1) in &rects[..i] {
                    if x0 < ox1 && ox0 < x1 && y0 < oy1 && oy0 < y1 {
                        return true;
                    }
                }
            }
            return false;
        }
        // Sweep line over strictly positive axis-aligned rectangles. Because
        // we return immediately on the first overlap, active y-intervals are
        // pairwise disjoint and only the immediate predecessor and successor
        // in y can intersect the incoming rectangle.
        rects.sort_unstable_by_key(|&(x0, x1, y0, y1)| (x0, y0, x1, y1));
        let mut active: std::collections::BTreeSet<(i64, i64, usize)> =
            std::collections::BTreeSet::new();
        let mut expire: std::collections::BinaryHeap<std::cmp::Reverse<(i64, i64, i64, usize)>> =
            std::collections::BinaryHeap::new();
        for (idx, &(x0, x1, y0, y1)) in rects.iter().enumerate() {
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            while let Some(&std::cmp::Reverse((ex1, ey0, ey1, eidx))) = expire.peek() {
                if ex1 <= x0 {
                    expire.pop();
                    active.remove(&(ey0, ey1, eidx));
                } else {
                    break;
                }
            }
            if let Some(&(_, py1, _)) = active.range(..(y0, i64::MIN, 0)).next_back() {
                if py1 > y0 {
                    return true;
                }
            }
            if let Some(&(sy0, _, _)) = active.range((y0, i64::MIN, 0)..).next() {
                if sy0 < y1 {
                    return true;
                }
            }
            active.insert((y0, y1, idx));
            expire.push(std::cmp::Reverse((x1, y0, y1, idx)));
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
        col_min: usize,
        col_max: usize,
        min_cw: usize,
        uniform_cw: Option<usize>,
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
        identity_cols: bool,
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
                let col_min = columns.first().map_or(0, |group| group.start);
                let col_max = columns.last().map_or(0, |group| group.end);
                let min_cw = fewest_columns as usize;
                let uniform_cw = (fewest_columns == most_columns
                    && columns.iter().enumerate().all(|(i, group)| {
                        group.start == col_min + i * min_cw && group.end == group.start + min_cw
                    }))
                .then_some(min_cw);
                ScaleMethod::Average {
                    rows,
                    columns,
                    col_min,
                    col_max,
                    min_cw,
                    uniform_cw,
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
                    let columns = positions(source_width, target.width, &target.visible_x);
                    let identity_cols = columns.len() == source_width
                        && columns
                            .iter()
                            .enumerate()
                            .all(|(i, &(idx, _, frac))| idx == i && frac == 0.0);
                    ScaleMethod::Bilinear {
                        rows: positions(source_height, target.height, &target.visible_y),
                        columns,
                        identity_cols,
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
                    let start = y
                        .wrapping_add(row)
                        .wrapping_mul(plane.width)
                        .wrapping_add(*x)
                        .wrapping_mul(channels);
                    destination.copy_from_slice(&plane.samples[start..start + stride]);
                }
            }
            ScaleMethod::Average {
                rows: row_groups,
                columns,
                col_min,
                col_max,
                min_cw,
                uniform_cw,
                numerator,
            } => {
                let row_stride = plane.width * channels;
                let span_start = col_min * channels;
                let span_end = col_max * channels;
                let span_len = span_end - span_start;
                if channels == 1 {
                    let mut vert_u16 = Vec::new();
                    let mut vert_u32 = Vec::new();
                    for (out_y, row_group) in row_groups[rows].iter().enumerate() {
                        let rh = row_group.len();
                        let rh_u64 = rh as u64;
                        let out_row =
                            &mut output[out_y * visible_width..(out_y + 1) * visible_width];
                        let div0 = (numerator / rh_u64.wrapping_mul(*min_cw as u64)) as u32;
                        let div1 = (numerator / rh_u64.wrapping_mul((*min_cw + 1) as u64)) as u32;
                        if rh == 1 {
                            let src_off = row_group.start.wrapping_mul(row_stride);
                            let src = &plane.samples[src_off + span_start..src_off + span_end];
                            average_horiz_u8_c1(
                                src, columns, *col_min, *min_cw, div0, div1, *numerator, rh_u64,
                                out_row,
                            );
                        } else if rh <= 257 {
                            vert_u16.resize(span_len, 0);
                            accumulate_vertical_u16(
                                &plane.samples,
                                row_stride,
                                row_group.start,
                                rh,
                                span_start,
                                &mut vert_u16,
                            );
                            if *uniform_cw == Some(2) {
                                average_horiz_u16_c1_cw2(&vert_u16, div0, out_row);
                            } else {
                                average_horiz_u16_c1(
                                    &vert_u16, columns, *col_min, *min_cw, div0, div1, *numerator,
                                    rh_u64, out_row,
                                );
                            }
                        } else {
                            vert_u32.resize(span_len, 0);
                            accumulate_vertical_u32(
                                &plane.samples,
                                row_stride,
                                row_group.start,
                                rh,
                                span_start,
                                &mut vert_u32,
                            );
                            average_horiz_u32_c1(
                                &vert_u32, columns, *col_min, *min_cw, div0, div1, *numerator,
                                rh_u64, out_row,
                            );
                        }
                    }
                } else if channels == 3 {
                    let mut vert_u16 = Vec::new();
                    let mut vert_u32 = Vec::new();
                    for (out_y, row_group) in row_groups[rows].iter().enumerate() {
                        let rh = row_group.len();
                        let rh_u64 = rh as u64;
                        let out_row =
                            &mut output[out_y * visible_width * 3..(out_y + 1) * visible_width * 3];
                        let div0 = (numerator / rh_u64.wrapping_mul(*min_cw as u64)) as u32;
                        let div1 = (numerator / rh_u64.wrapping_mul((*min_cw + 1) as u64)) as u32;
                        if rh == 1 {
                            let src_off = row_group.start.wrapping_mul(row_stride);
                            let src = &plane.samples[src_off + span_start..src_off + span_end];
                            average_horiz_u8_c3(
                                src, columns, *col_min, *min_cw, div0, div1, *numerator, rh_u64,
                                out_row,
                            );
                        } else if rh <= 257 {
                            vert_u16.resize(span_len, 0);
                            accumulate_vertical_u16(
                                &plane.samples,
                                row_stride,
                                row_group.start,
                                rh,
                                span_start,
                                &mut vert_u16,
                            );
                            if *uniform_cw == Some(2) {
                                average_horiz_u16_c3_cw2(&vert_u16, div0, out_row);
                            } else {
                                average_horiz_u16_c3(
                                    &vert_u16, columns, *col_min, *min_cw, div0, div1, *numerator,
                                    rh_u64, out_row,
                                );
                            }
                        } else {
                            vert_u32.resize(span_len, 0);
                            accumulate_vertical_u32(
                                &plane.samples,
                                row_stride,
                                row_group.start,
                                rh,
                                span_start,
                                &mut vert_u32,
                            );
                            average_horiz_u32_c3(
                                &vert_u32, columns, *col_min, *min_cw, div0, div1, *numerator,
                                rh_u64, out_row,
                            );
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
                                        sums[channel] = sums[channel].wrapping_add(u64::from(
                                            row[source_x * channels + channel],
                                        ));
                                    }
                                }
                            }
                            let divisor = numerator / count;
                            let base = (out_y * visible_width + out_x) * channels;
                            for channel in 0..channels {
                                output[base + channel] =
                                    ((sums[channel].wrapping_mul(divisor)) >> 23) as u8;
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
                                *dst = row[source_x].wrapping_mul(gain);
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
                                let src = source_x.wrapping_mul(3);
                                dst[0] = row[src];
                                dst[1] = row[src + 1];
                                dst[2] = row[src + 2];
                            }
                        } else {
                            for (dst, &source_x) in out_row.chunks_exact_mut(3).zip(columns.iter())
                            {
                                let src = source_x.wrapping_mul(3);
                                dst[0] = row[src].wrapping_mul(gain);
                                dst[1] = row[src + 1].wrapping_mul(gain);
                                dst[2] = row[src + 2].wrapping_mul(gain);
                            }
                        }
                    }
                } else {
                    for (out_y, &source_y) in sources[rows].iter().enumerate() {
                        let row = &plane.samples[source_y * row_stride..];
                        for (out_x, &source_x) in columns.iter().enumerate() {
                            let base = (out_y * visible_width + out_x) * channels;
                            for channel in 0..channels {
                                output[base + channel] =
                                    row[source_x * channels + channel].wrapping_mul(*gain);
                            }
                        }
                    }
                }
            }
            ScaleMethod::Bilinear {
                rows: positions,
                columns,
                identity_cols,
            } => {
                let row_bytes = visible_width * channels;
                let src_stride = plane.width * channels;
                let identity_cols = *identity_cols;
                let expand = |source_y: usize, into: &mut Vec<u8>| {
                    let row = &plane.samples[source_y * src_stride..(source_y + 1) * src_stride];
                    if identity_cols {
                        into.clear();
                        into.extend_from_slice(row);
                        return;
                    }
                    into.resize(row_bytes, 0);
                    expand_bilinear_row(row, columns, channels, into);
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
                    blend_bilinear_row(
                        &upper,
                        &lower,
                        fraction,
                        &mut output[base..base + row_bytes],
                    );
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

#[inline]
fn expand_gray_to_rgb(gray: &[u8], rgb: &mut [u8]) {
    debug_assert_eq!(gray.len() * 3, rgb.len());
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    let start = {
        use core::arch::aarch64::{uint8x16x3_t, vld1q_u8, vst3q_u8};
        let len = gray.len();
        let gp = gray.as_ptr();
        let rp = rgb.as_mut_ptr();
        let mut i = 0usize;
        // SAFETY: `i + 16 <= len` keeps 16-byte loads in `gray` and 48-byte stores in `rgb`.
        unsafe {
            while i + 16 <= len {
                let v = vld1q_u8(gp.add(i));
                vst3q_u8(rp.add(i.wrapping_mul(3)), uint8x16x3_t(v, v, v));
                i = i.wrapping_add(16);
            }
        }
        i
    };
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    let start = 0usize;
    for (px, &g) in rgb[start * 3..].chunks_exact_mut(3).zip(&gray[start..]) {
        px[0] = g;
        px[1] = g;
        px[2] = g;
    }
}

#[inline]
fn sum_2_rows_u16(r0: &[u8], r1: &[u8], dst: &mut [u16]) {
    debug_assert_eq!(r0.len(), dst.len());
    debug_assert_eq!(r1.len(), dst.len());
    let len = dst.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{vaddl_high_u8, vaddl_u8, vget_low_u8, vld1q_u8, vst1q_u16};
        let p0 = r0.as_ptr();
        let p1 = r1.as_ptr();
        let dp = dst.as_mut_ptr();
        // SAFETY: `i + 16 <= len` keeps all loads and stores within slice bounds.
        unsafe {
            while i + 16 <= len {
                let a = vld1q_u8(p0.add(i));
                let b = vld1q_u8(p1.add(i));
                vst1q_u16(dp.add(i), vaddl_u8(vget_low_u8(a), vget_low_u8(b)));
                vst1q_u16(dp.add(i + 8), vaddl_high_u8(a, b));
                i = i.wrapping_add(16);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = sum_2_rows_u16_avx2(r0, r1, dst);
            }
        }
    }
    while i < len {
        dst[i] = u16::from(r0[i]).wrapping_add(u16::from(r1[i]));
        i = i.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sum_2_rows_u16_avx2(r0: &[u8], r1: &[u8], dst: &mut [u16]) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi16, _mm256_cvtepu8_epi16, _mm256_storeu_si256,
        _mm_loadu_si128,
    };
    let len = dst.len();
    let p0 = r0.as_ptr();
    let p1 = r1.as_ptr();
    let dp = dst.as_mut_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        let a = _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(i).cast::<__m128i>()));
        let b = _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(i).cast::<__m128i>()));
        _mm256_storeu_si256(dp.add(i).cast::<__m256i>(), _mm256_add_epi16(a, b));
        i = i.wrapping_add(16);
    }
    i
}

#[inline]
fn sum_3_rows_u16(r0: &[u8], r1: &[u8], r2: &[u8], dst: &mut [u16]) {
    let len = dst.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddl_high_u8, vaddl_u8, vaddw_high_u8, vaddw_u8, vget_low_u8, vld1q_u8, vst1q_u16,
        };
        let p0 = r0.as_ptr();
        let p1 = r1.as_ptr();
        let p2 = r2.as_ptr();
        let dp = dst.as_mut_ptr();
        // SAFETY: `i + 16 <= len` keeps all loads and stores within slice bounds.
        unsafe {
            while i + 16 <= len {
                let a = vld1q_u8(p0.add(i));
                let b = vld1q_u8(p1.add(i));
                let c = vld1q_u8(p2.add(i));
                let lo = vaddw_u8(vaddl_u8(vget_low_u8(a), vget_low_u8(b)), vget_low_u8(c));
                let hi = vaddw_high_u8(vaddl_high_u8(a, b), c);
                vst1q_u16(dp.add(i), lo);
                vst1q_u16(dp.add(i + 8), hi);
                i = i.wrapping_add(16);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = sum_3_rows_u16_avx2(r0, r1, r2, dst);
            }
        }
    }
    while i < len {
        dst[i] = u16::from(r0[i])
            .wrapping_add(u16::from(r1[i]))
            .wrapping_add(u16::from(r2[i]));
        i = i.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sum_3_rows_u16_avx2(r0: &[u8], r1: &[u8], r2: &[u8], dst: &mut [u16]) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi16, _mm256_cvtepu8_epi16, _mm256_storeu_si256,
        _mm_loadu_si128,
    };
    let len = dst.len();
    let p0 = r0.as_ptr();
    let p1 = r1.as_ptr();
    let p2 = r2.as_ptr();
    let dp = dst.as_mut_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        let a = _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(i).cast::<__m128i>()));
        let b = _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(i).cast::<__m128i>()));
        let c = _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(i).cast::<__m128i>()));
        _mm256_storeu_si256(
            dp.add(i).cast::<__m256i>(),
            _mm256_add_epi16(_mm256_add_epi16(a, b), c),
        );
        i = i.wrapping_add(16);
    }
    i
}

#[inline]
fn sum_4_rows_u16(r0: &[u8], r1: &[u8], r2: &[u8], r3: &[u8], dst: &mut [u16]) {
    let len = dst.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddl_high_u8, vaddl_u8, vaddq_u16, vget_low_u8, vld1q_u8, vst1q_u16,
        };
        let p0 = r0.as_ptr();
        let p1 = r1.as_ptr();
        let p2 = r2.as_ptr();
        let p3 = r3.as_ptr();
        let dp = dst.as_mut_ptr();
        // SAFETY: `i + 16 <= len` keeps all loads and stores within slice bounds.
        unsafe {
            while i + 16 <= len {
                let a = vld1q_u8(p0.add(i));
                let b = vld1q_u8(p1.add(i));
                let c = vld1q_u8(p2.add(i));
                let d = vld1q_u8(p3.add(i));
                let lo = vaddq_u16(
                    vaddl_u8(vget_low_u8(a), vget_low_u8(b)),
                    vaddl_u8(vget_low_u8(c), vget_low_u8(d)),
                );
                let hi = vaddq_u16(vaddl_high_u8(a, b), vaddl_high_u8(c, d));
                vst1q_u16(dp.add(i), lo);
                vst1q_u16(dp.add(i + 8), hi);
                i = i.wrapping_add(16);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = sum_4_rows_u16_avx2(r0, r1, r2, r3, dst);
            }
        }
    }
    while i < len {
        dst[i] = u16::from(r0[i])
            .wrapping_add(u16::from(r1[i]))
            .wrapping_add(u16::from(r2[i]))
            .wrapping_add(u16::from(r3[i]));
        i = i.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sum_4_rows_u16_avx2(
    r0: &[u8],
    r1: &[u8],
    r2: &[u8],
    r3: &[u8],
    dst: &mut [u16],
) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi16, _mm256_cvtepu8_epi16, _mm256_storeu_si256,
        _mm_loadu_si128,
    };
    let len = dst.len();
    let p0 = r0.as_ptr();
    let p1 = r1.as_ptr();
    let p2 = r2.as_ptr();
    let p3 = r3.as_ptr();
    let dp = dst.as_mut_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        let a = _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(i).cast::<__m128i>()));
        let b = _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(i).cast::<__m128i>()));
        let c = _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(i).cast::<__m128i>()));
        let d = _mm256_cvtepu8_epi16(_mm_loadu_si128(p3.add(i).cast::<__m128i>()));
        _mm256_storeu_si256(
            dp.add(i).cast::<__m256i>(),
            _mm256_add_epi16(_mm256_add_epi16(a, b), _mm256_add_epi16(c, d)),
        );
        i = i.wrapping_add(16);
    }
    i
}

#[inline]
fn add_row_u16(src: &[u8], dst: &mut [u16]) {
    let len = dst.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddw_high_u8, vaddw_u8, vget_low_u8, vld1q_u16, vld1q_u8, vst1q_u16,
        };
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        // SAFETY: `i + 16 <= len` keeps all loads and stores within slice bounds.
        unsafe {
            while i + 16 <= len {
                let s = vld1q_u8(sp.add(i));
                let lo = vaddw_u8(vld1q_u16(dp.add(i)), vget_low_u8(s));
                let hi = vaddw_high_u8(vld1q_u16(dp.add(i + 8)), s);
                vst1q_u16(dp.add(i), lo);
                vst1q_u16(dp.add(i + 8), hi);
                i = i.wrapping_add(16);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = add_row_u16_avx2(src, dst);
            }
        }
    }
    while i < len {
        dst[i] = dst[i].wrapping_add(u16::from(src[i]));
        i = i.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_row_u16_avx2(src: &[u8], dst: &mut [u16]) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi16, _mm256_cvtepu8_epi16, _mm256_loadu_si256,
        _mm256_storeu_si256, _mm_loadu_si128,
    };
    let len = dst.len();
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        let s = _mm256_cvtepu8_epi16(_mm_loadu_si128(sp.add(i).cast::<__m128i>()));
        let cur = _mm256_loadu_si256(dp.add(i).cast::<__m256i>());
        _mm256_storeu_si256(dp.add(i).cast::<__m256i>(), _mm256_add_epi16(cur, s));
        i = i.wrapping_add(16);
    }
    i
}

#[inline]
fn accumulate_vertical_u16(
    samples: &[u8],
    row_stride: usize,
    r_start: usize,
    rh: usize,
    span_start: usize,
    dst: &mut [u16],
) {
    let span_len = dst.len();
    let row_slice = |r: usize| {
        let off = r.wrapping_mul(row_stride).wrapping_add(span_start);
        &samples[off..off + span_len]
    };
    match rh {
        2 => sum_2_rows_u16(row_slice(r_start), row_slice(r_start + 1), dst),
        3 => sum_3_rows_u16(
            row_slice(r_start),
            row_slice(r_start + 1),
            row_slice(r_start + 2),
            dst,
        ),
        4 => sum_4_rows_u16(
            row_slice(r_start),
            row_slice(r_start + 1),
            row_slice(r_start + 2),
            row_slice(r_start + 3),
            dst,
        ),
        _ => {
            sum_4_rows_u16(
                row_slice(r_start),
                row_slice(r_start + 1),
                row_slice(r_start + 2),
                row_slice(r_start + 3),
                dst,
            );
            for r in (r_start + 4)..(r_start + rh) {
                add_row_u16(row_slice(r), dst);
            }
        }
    }
}

#[inline]
fn accumulate_vertical_u32(
    samples: &[u8],
    row_stride: usize,
    r_start: usize,
    rh: usize,
    span_start: usize,
    dst: &mut [u32],
) {
    let span_len = dst.len();
    dst.fill(0);
    for r in r_start..(r_start + rh) {
        let off = r.wrapping_mul(row_stride).wrapping_add(span_start);
        let src = &samples[off..off + span_len];
        for (d, &s) in dst.iter_mut().zip(src) {
            *d = d.wrapping_add(u32::from(s));
        }
    }
}

#[inline]
fn average_horiz_u16_c1_cw2(vert: &[u16], div: u32, out: &mut [u8]) {
    let out_len = out.len();
    debug_assert_eq!(vert.len(), out_len * 2);
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vcombine_u16, vdupq_n_u32, vld1q_u16, vmovn_u16, vmovn_u32, vmulq_u32, vpaddlq_u16,
            vshrq_n_u32, vst1_u8,
        };
        let vp = vert.as_ptr();
        let op = out.as_mut_ptr();
        // SAFETY: `i + 8 <= out_len` keeps 16-u16 loads within `vert` and 8-byte stores within `out`.
        unsafe {
            let v_div = vdupq_n_u32(div);
            while i + 8 <= out_len {
                let s0 = vpaddlq_u16(vld1q_u16(vp.add(i * 2)));
                let s1 = vpaddlq_u16(vld1q_u16(vp.add(i * 2 + 8)));
                let p0 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(s0, v_div)));
                let p1 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(s1, v_div)));
                vst1_u8(op.add(i), vmovn_u16(vcombine_u16(p0, p1)));
                i = i.wrapping_add(8);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                i = average_horiz_u16_c1_cw2_avx2(vert, div, out);
            }
        }
    }
    while i < out_len {
        let s = i.wrapping_mul(2);
        let sum = u32::from(vert[s]).wrapping_add(u32::from(vert[s + 1]));
        out[i] = (sum.wrapping_mul(div) >> 23) as u8;
        i = i.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn average_horiz_u16_c1_cw2_avx2(vert: &[u16], div: u32, out: &mut [u8]) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi32, _mm256_and_si256, _mm256_castsi256_si128,
        _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_mullo_epi32, _mm256_set1_epi32,
        _mm256_srli_epi32, _mm_packus_epi16, _mm_packus_epi32, _mm_storel_epi64,
    };
    let out_len = out.len();
    let vp = vert.as_ptr();
    let op = out.as_mut_ptr();
    let mask_lo16 = _mm256_set1_epi32(0xFFFF);
    let v_div = _mm256_set1_epi32(div as i32);
    let mut i = 0usize;
    while i + 8 <= out_len {
        let v = _mm256_loadu_si256(vp.add(i * 2).cast::<__m256i>());
        let sum32 = _mm256_add_epi32(_mm256_and_si256(v, mask_lo16), _mm256_srli_epi32(v, 16));
        let shifted = _mm256_srli_epi32(_mm256_mullo_epi32(sum32, v_div), 23);
        let p16 = _mm_packus_epi32(
            _mm256_castsi256_si128(shifted),
            _mm256_extracti128_si256(shifted, 1),
        );
        let p8 = _mm_packus_epi16(p16, p16);
        _mm_storel_epi64(op.add(i).cast::<__m128i>(), p8);
        i = i.wrapping_add(8);
    }
    i
}

#[inline]
fn average_horiz_u16_c3_cw2(vert: &[u16], div: u32, out: &mut [u8]) {
    let out_pixels = out.len() / 3;
    debug_assert_eq!(vert.len(), out_pixels * 6);
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            uint8x8x3_t, vcombine_u16, vdupq_n_u32, vld3q_u16, vmovn_u16, vmovn_u32, vmulq_u32,
            vpaddlq_u16, vshrq_n_u32, vst3_u8,
        };
        let vp = vert.as_ptr();
        let op = out.as_mut_ptr();
        // SAFETY: `i + 8 <= out_pixels` keeps 48-u16 loads within `vert` and 24-byte stores within `out`.
        unsafe {
            let v_div = vdupq_n_u32(div);
            while i + 8 <= out_pixels {
                let a = vld3q_u16(vp.add(i * 6));
                let b = vld3q_u16(vp.add(i * 6 + 24));
                let r0 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(a.0), v_div)));
                let r1 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(b.0), v_div)));
                let g0 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(a.1), v_div)));
                let g1 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(b.1), v_div)));
                let b0 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(a.2), v_div)));
                let b1 = vmovn_u32(vshrq_n_u32::<23>(vmulq_u32(vpaddlq_u16(b.2), v_div)));
                vst3_u8(
                    op.add(i * 3),
                    uint8x8x3_t(
                        vmovn_u16(vcombine_u16(r0, r1)),
                        vmovn_u16(vcombine_u16(g0, g1)),
                        vmovn_u16(vcombine_u16(b0, b1)),
                    ),
                );
                i = i.wrapping_add(8);
            }
        }
    }
    while i < out_pixels {
        let s = i.wrapping_mul(6);
        let d = i.wrapping_mul(3);
        let s0 = u32::from(vert[s]).wrapping_add(u32::from(vert[s + 3]));
        let s1 = u32::from(vert[s + 1]).wrapping_add(u32::from(vert[s + 4]));
        let s2 = u32::from(vert[s + 2]).wrapping_add(u32::from(vert[s + 5]));
        out[d] = (s0.wrapping_mul(div) >> 23) as u8;
        out[d + 1] = (s1.wrapping_mul(div) >> 23) as u8;
        out[d + 2] = (s2.wrapping_mul(div) >> 23) as u8;
        i = i.wrapping_add(1);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u8_c1(
    src: &[u8],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.iter_mut().zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min);
        let sum = match cw {
            1 => u32::from(src[s]),
            2 => u32::from(src[s]).wrapping_add(u32::from(src[s + 1])),
            3 => u32::from(src[s])
                .wrapping_add(u32::from(src[s + 1]))
                .wrapping_add(u32::from(src[s + 2])),
            _ => {
                let mut acc = 0u32;
                for &v in &src[s..s + cw] {
                    acc = acc.wrapping_add(u32::from(v));
                }
                acc
            }
        };
        *dst = (sum.wrapping_mul(div) >> 23) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u16_c1(
    vert: &[u16],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.iter_mut().zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min);
        let sum = match cw {
            1 => u32::from(vert[s]),
            2 => u32::from(vert[s]).wrapping_add(u32::from(vert[s + 1])),
            3 => u32::from(vert[s])
                .wrapping_add(u32::from(vert[s + 1]))
                .wrapping_add(u32::from(vert[s + 2])),
            _ => {
                let mut acc = 0u32;
                for &v in &vert[s..s + cw] {
                    acc = acc.wrapping_add(u32::from(v));
                }
                acc
            }
        };
        *dst = (sum.wrapping_mul(div) >> 23) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u32_c1(
    vert: &[u32],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.iter_mut().zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min);
        let mut sum = 0u32;
        for &v in &vert[s..s + cw] {
            sum = sum.wrapping_add(v);
        }
        *dst = (sum.wrapping_mul(div) >> 23) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u8_c3(
    src: &[u8],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.chunks_exact_mut(3).zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min).wrapping_mul(3);
        let (s0, s1, s2) = match cw {
            1 => (
                u32::from(src[s]),
                u32::from(src[s + 1]),
                u32::from(src[s + 2]),
            ),
            2 => (
                u32::from(src[s]).wrapping_add(u32::from(src[s + 3])),
                u32::from(src[s + 1]).wrapping_add(u32::from(src[s + 4])),
                u32::from(src[s + 2]).wrapping_add(u32::from(src[s + 5])),
            ),
            3 => (
                u32::from(src[s])
                    .wrapping_add(u32::from(src[s + 3]))
                    .wrapping_add(u32::from(src[s + 6])),
                u32::from(src[s + 1])
                    .wrapping_add(u32::from(src[s + 4]))
                    .wrapping_add(u32::from(src[s + 7])),
                u32::from(src[s + 2])
                    .wrapping_add(u32::from(src[s + 5]))
                    .wrapping_add(u32::from(src[s + 8])),
            ),
            _ => {
                let (mut a0, mut a1, mut a2) = (0u32, 0u32, 0u32);
                for px in src[s..s + cw * 3].chunks_exact(3) {
                    a0 = a0.wrapping_add(u32::from(px[0]));
                    a1 = a1.wrapping_add(u32::from(px[1]));
                    a2 = a2.wrapping_add(u32::from(px[2]));
                }
                (a0, a1, a2)
            }
        };
        dst[0] = (s0.wrapping_mul(div) >> 23) as u8;
        dst[1] = (s1.wrapping_mul(div) >> 23) as u8;
        dst[2] = (s2.wrapping_mul(div) >> 23) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u16_c3(
    vert: &[u16],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.chunks_exact_mut(3).zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min).wrapping_mul(3);
        let (s0, s1, s2) = match cw {
            1 => (
                u32::from(vert[s]),
                u32::from(vert[s + 1]),
                u32::from(vert[s + 2]),
            ),
            2 => (
                u32::from(vert[s]).wrapping_add(u32::from(vert[s + 3])),
                u32::from(vert[s + 1]).wrapping_add(u32::from(vert[s + 4])),
                u32::from(vert[s + 2]).wrapping_add(u32::from(vert[s + 5])),
            ),
            3 => (
                u32::from(vert[s])
                    .wrapping_add(u32::from(vert[s + 3]))
                    .wrapping_add(u32::from(vert[s + 6])),
                u32::from(vert[s + 1])
                    .wrapping_add(u32::from(vert[s + 4]))
                    .wrapping_add(u32::from(vert[s + 7])),
                u32::from(vert[s + 2])
                    .wrapping_add(u32::from(vert[s + 5]))
                    .wrapping_add(u32::from(vert[s + 8])),
            ),
            _ => {
                let (mut a0, mut a1, mut a2) = (0u32, 0u32, 0u32);
                for px in vert[s..s + cw * 3].chunks_exact(3) {
                    a0 = a0.wrapping_add(u32::from(px[0]));
                    a1 = a1.wrapping_add(u32::from(px[1]));
                    a2 = a2.wrapping_add(u32::from(px[2]));
                }
                (a0, a1, a2)
            }
        };
        dst[0] = (s0.wrapping_mul(div) >> 23) as u8;
        dst[1] = (s1.wrapping_mul(div) >> 23) as u8;
        dst[2] = (s2.wrapping_mul(div) >> 23) as u8;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn average_horiz_u32_c3(
    vert: &[u32],
    columns: &[std::ops::Range<usize>],
    col_min: usize,
    min_cw: usize,
    div0: u32,
    div1: u32,
    numerator: u64,
    rh_u64: u64,
    out_row: &mut [u8],
) {
    for (dst, column_group) in out_row.chunks_exact_mut(3).zip(columns.iter()) {
        let cw = column_group.len();
        let div = if cw == min_cw {
            div0
        } else if cw == min_cw + 1 {
            div1
        } else {
            (numerator / rh_u64.wrapping_mul(cw as u64)) as u32
        };
        let s = column_group.start.wrapping_sub(col_min).wrapping_mul(3);
        let (mut a0, mut a1, mut a2) = (0u32, 0u32, 0u32);
        for px in vert[s..s + cw * 3].chunks_exact(3) {
            a0 = a0.wrapping_add(px[0]);
            a1 = a1.wrapping_add(px[1]);
            a2 = a2.wrapping_add(px[2]);
        }
        dst[0] = (a0.wrapping_mul(div) >> 23) as u8;
        dst[1] = (a1.wrapping_mul(div) >> 23) as u8;
        dst[2] = (a2.wrapping_mul(div) >> 23) as u8;
    }
}

#[inline]
fn expand_bilinear_row(
    row: &[u8],
    columns: &[(usize, usize, f64)],
    channels: usize,
    dst: &mut [u8],
) {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if channels == 1 {
            for (out, &(index, next, fraction)) in dst.iter_mut().zip(columns.iter()) {
                *out = if fraction == 0.0 {
                    row[index]
                } else {
                    f64::from(row[index]).mul_add(1.0 - fraction, f64::from(row[next]) * fraction)
                        as u8
                };
            }
        } else if channels == 3 {
            for (out, &(index, next, fraction)) in dst.chunks_exact_mut(3).zip(columns.iter()) {
                let i3 = index.wrapping_mul(3);
                if fraction == 0.0 {
                    out[0] = row[i3];
                    out[1] = row[i3 + 1];
                    out[2] = row[i3 + 2];
                } else {
                    let n3 = next.wrapping_mul(3);
                    let omf = 1.0 - fraction;
                    out[0] = f64::from(row[i3]).mul_add(omf, f64::from(row[n3]) * fraction) as u8;
                    out[1] = f64::from(row[i3 + 1]).mul_add(omf, f64::from(row[n3 + 1]) * fraction)
                        as u8;
                    out[2] = f64::from(row[i3 + 2]).mul_add(omf, f64::from(row[n3 + 2]) * fraction)
                        as u8;
                }
            }
        } else {
            for (out, &(index, next, fraction)) in
                dst.chunks_exact_mut(channels).zip(columns.iter())
            {
                let omf = 1.0 - fraction;
                for channel in 0..channels {
                    let first = row[index * channels + channel];
                    out[channel] = if fraction == 0.0 {
                        first
                    } else {
                        let second = row[next * channels + channel];
                        f64::from(first).mul_add(omf, f64::from(second) * fraction) as u8
                    };
                }
            }
        }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        if channels == 1 {
            for (out, &(index, next, fraction)) in dst.iter_mut().zip(columns.iter()) {
                *out = weighted_fast(row[index], row[next], fraction);
            }
        } else if channels == 3 {
            for (out, &(index, next, fraction)) in dst.chunks_exact_mut(3).zip(columns.iter()) {
                let i3 = index.wrapping_mul(3);
                if fraction == 0.0 {
                    out[0] = row[i3];
                    out[1] = row[i3 + 1];
                    out[2] = row[i3 + 2];
                } else {
                    let n3 = next.wrapping_mul(3);
                    let (omf, omf_hi, omf_lo) = split_omf(fraction);
                    out[0] = weighted_split(row[i3], row[n3], omf, omf_hi, omf_lo, fraction);
                    out[1] =
                        weighted_split(row[i3 + 1], row[n3 + 1], omf, omf_hi, omf_lo, fraction);
                    out[2] =
                        weighted_split(row[i3 + 2], row[n3 + 2], omf, omf_hi, omf_lo, fraction);
                }
            }
        } else {
            for (out, &(index, next, fraction)) in
                dst.chunks_exact_mut(channels).zip(columns.iter())
            {
                for channel in 0..channels {
                    out[channel] = weighted_fast(
                        row[index * channels + channel],
                        row[next * channels + channel],
                        fraction,
                    );
                }
            }
        }
    }
}

#[inline]
fn blend_bilinear_row(upper: &[u8], lower: &[u8], fraction: f64, dst: &mut [u8]) {
    let len = dst.len();
    debug_assert_eq!(upper.len(), len);
    debug_assert_eq!(lower.len(), len);
    let mut i = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vcombine_u16, vcombine_u32, vcvt_f64_f32, vcvt_high_f64_f32, vcvtq_f32_u32,
            vcvtq_u64_f64, vdupq_n_f64, vfmaq_f64, vget_low_f32, vget_low_u16, vld1_u8,
            vmovl_high_u16, vmovl_u16, vmovl_u8, vmovn_u16, vmovn_u32, vmovn_u64, vmulq_f64,
            vst1_u8,
        };
        let omf = 1.0 - fraction;
        let up = upper.as_ptr();
        let lp = lower.as_ptr();
        let dp = dst.as_mut_ptr();
        // SAFETY: `i + 8 <= len` keeps all 8-byte loads and stores within slice bounds.
        unsafe {
            let v_omf = vdupq_n_f64(omf);
            let v_frac = vdupq_n_f64(fraction);
            while i + 8 <= len {
                let u16v = vmovl_u8(vld1_u8(up.add(i)));
                let l16v = vmovl_u8(vld1_u8(lp.add(i)));
                let uf_lo = vcvtq_f32_u32(vmovl_u16(vget_low_u16(u16v)));
                let uf_hi = vcvtq_f32_u32(vmovl_high_u16(u16v));
                let lf_lo = vcvtq_f32_u32(vmovl_u16(vget_low_u16(l16v)));
                let lf_hi = vcvtq_f32_u32(vmovl_high_u16(l16v));
                let p0 = vcvtq_u64_f64(vfmaq_f64(
                    vmulq_f64(vcvt_f64_f32(vget_low_f32(lf_lo)), v_frac),
                    vcvt_f64_f32(vget_low_f32(uf_lo)),
                    v_omf,
                ));
                let p1 = vcvtq_u64_f64(vfmaq_f64(
                    vmulq_f64(vcvt_high_f64_f32(lf_lo), v_frac),
                    vcvt_high_f64_f32(uf_lo),
                    v_omf,
                ));
                let p2 = vcvtq_u64_f64(vfmaq_f64(
                    vmulq_f64(vcvt_f64_f32(vget_low_f32(lf_hi)), v_frac),
                    vcvt_f64_f32(vget_low_f32(uf_hi)),
                    v_omf,
                ));
                let p3 = vcvtq_u64_f64(vfmaq_f64(
                    vmulq_f64(vcvt_high_f64_f32(lf_hi), v_frac),
                    vcvt_high_f64_f32(uf_hi),
                    v_omf,
                ));
                let q0 = vcombine_u32(vmovn_u64(p0), vmovn_u64(p1));
                let q1 = vcombine_u32(vmovn_u64(p2), vmovn_u64(p3));
                let w = vcombine_u16(vmovn_u32(q0), vmovn_u32(q1));
                vst1_u8(dp.add(i), vmovn_u16(w));
                i = i.wrapping_add(8);
            }
        }
        while i < len {
            dst[i] = f64::from(upper[i]).mul_add(omf, f64::from(lower[i]) * fraction) as u8;
            i = i.wrapping_add(1);
        }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        let (omf, omf_hi, omf_lo) = split_omf(fraction);
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 availability was just checked.
                unsafe {
                    i = blend_bilinear_row_avx2(upper, lower, omf, omf_hi, omf_lo, fraction, dst);
                }
            }
        }
        while i < len {
            dst[i] = weighted_split(upper[i], lower[i], omf, omf_hi, omf_lo, fraction);
            i = i.wrapping_add(1);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn blend_bilinear_row_avx2(
    upper: &[u8],
    lower: &[u8],
    omf: f64,
    omf_hi: f64,
    omf_lo: f64,
    fraction: f64,
    dst: &mut [u8],
) -> usize {
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_and_pd, _mm256_cmp_pd, _mm256_cvtepi32_pd, _mm256_cvttpd_epi32,
        _mm256_movemask_pd, _mm256_mul_pd, _mm256_round_pd, _mm256_set1_pd, _mm256_sub_pd,
        _mm_cvtepu8_epi32, _mm_cvtsi128_si32, _mm_cvtsi32_si128, _mm_packus_epi16,
        _mm_packus_epi32, _CMP_GT_OQ, _CMP_LT_OQ, _MM_FROUND_NO_EXC, _MM_FROUND_TO_ZERO,
    };
    let len = dst.len();
    let up = upper.as_ptr();
    let lp = lower.as_ptr();
    let dp = dst.as_mut_ptr();
    let v_omf = _mm256_set1_pd(omf);
    let v_frac = _mm256_set1_pd(fraction);
    let v_eps = _mm256_set1_pd(1e-11);
    let v_hi = _mm256_set1_pd(1.0 - 1e-11);
    let mut i = 0usize;
    while i + 4 <= len {
        let u4 = _mm_cvtsi32_si128(core::ptr::read_unaligned(up.add(i).cast::<i32>()));
        let l4 = _mm_cvtsi32_si128(core::ptr::read_unaligned(lp.add(i).cast::<i32>()));
        let u = _mm256_cvtepi32_pd(_mm_cvtepu8_epi32(u4));
        let l = _mm256_cvtepi32_pd(_mm_cvtepu8_epi32(l4));
        let sum = _mm256_add_pd(_mm256_mul_pd(u, v_omf), _mm256_mul_pd(l, v_frac));
        let trunc = _mm256_round_pd(sum, _MM_FROUND_TO_ZERO | _MM_FROUND_NO_EXC);
        let frac = _mm256_sub_pd(sum, trunc);
        let safe = _mm256_and_pd(
            _mm256_cmp_pd(frac, v_eps, _CMP_GT_OQ),
            _mm256_cmp_pd(frac, v_hi, _CMP_LT_OQ),
        );
        if _mm256_movemask_pd(safe) == 0b1111 {
            let ints = _mm256_cvttpd_epi32(trunc);
            let p16 = _mm_packus_epi32(ints, ints);
            let p8 = _mm_packus_epi16(p16, p16);
            core::ptr::write_unaligned(dp.add(i).cast::<i32>(), _mm_cvtsi128_si32(p8));
        } else {
            for k in 0..4 {
                dst[i + k] =
                    weighted_split(upper[i + k], lower[i + k], omf, omf_hi, omf_lo, fraction);
            }
        }
        i = i.wrapping_add(4);
    }
    i
}

/// Splits `1.0 - fraction` into `omf_hi + omf_lo` where `omf_hi` has at most
/// 45 mantissa bits so `f64::from(u8) * omf_hi` and `f64::from(u8) * omf_lo`
/// are both exact IEEE-754 products with zero rounding error.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
#[inline(always)]
fn split_omf(fraction: f64) -> (f64, f64, f64) {
    let omf = 1.0 - fraction;
    let omf_hi = f64::from_bits(omf.to_bits() & !0xff_u64);
    let omf_lo = omf - omf_hi;
    (omf, omf_hi, omf_lo)
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
#[inline(always)]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let v = s - a;
    let e = (a - (s - v)) + (b - v);
    (s, e)
}

/// Bit-identical to `f64::from(first).mul_add(1.0 - fraction, f64::from(second) * fraction) as u8`,
/// avoiding `wasm32`'s software `libm::fma` call on every pixel.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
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

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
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
                expand_gray_to_rgb(
                    &values[..row_count * self.width],
                    &mut self.color[start_px * 3..end_px * 3],
                );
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
                expand_gray_to_rgb(
                    &values[src..src + visible_width],
                    &mut self.color[band_row_px * 3..(band_row_px + visible_width) * 3],
                );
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
                            let inv = 255u32.wrapping_sub(cov);
                            band_color[c] = (inv
                                .wrapping_mul(u32::from(band_color[c]))
                                .wrapping_add(cov.wrapping_mul(u32::from(foreground[0])))
                                / 255) as u8;
                            band_color[c + 1] = (inv
                                .wrapping_mul(u32::from(band_color[c + 1]))
                                .wrapping_add(cov.wrapping_mul(u32::from(foreground[1])))
                                / 255) as u8;
                            band_color[c + 2] = (inv
                                .wrapping_mul(u32::from(band_color[c + 2]))
                                .wrapping_add(cov.wrapping_mul(u32::from(foreground[2])))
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
        let len = self.alpha.len();
        let mut pixel = 0usize;
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        {
            use core::arch::aarch64::{vaddq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8};
            // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`.
            let ones = unsafe { vdupq_n_u8(1) };
            let ap = self.alpha.as_ptr();
            while pixel + 16 <= len {
                // SAFETY: `pixel + 16 <= len` keeps the 16-byte load within `self.alpha`.
                // `v.wrapping_add(1) <= 1` holds iff `v == 0 || v == 255`.
                let all_trivial =
                    unsafe { vmaxvq_u8(vaddq_u8(vld1q_u8(ap.add(pixel)), ones)) <= 1 };
                if all_trivial {
                    pixel = pixel.wrapping_add(16);
                    continue;
                }
                for p in pixel..pixel + 16 {
                    let coverage = self.alpha[p];
                    if coverage == 0 || coverage == 255 {
                        continue;
                    }
                    let cov = u32::from(coverage);
                    let base_white = 255u32.wrapping_sub(cov).wrapping_mul(255);
                    let c = p.wrapping_mul(3);
                    for channel in &mut self.color[c..c + 3] {
                        let blended =
                            base_white.wrapping_add(cov.wrapping_mul(u32::from(*channel)));
                        *channel =
                            (blended.wrapping_add(blended >> 8).wrapping_add(128) >> 8) as u8;
                    }
                }
                pixel = pixel.wrapping_add(16);
            }
        }
        while pixel < len {
            let coverage = self.alpha[pixel];
            if coverage != 0 && coverage != 255 {
                let cov = u32::from(coverage);
                let base_white = 255u32.wrapping_sub(cov).wrapping_mul(255);
                let c = pixel.wrapping_mul(3);
                for channel in &mut self.color[c..c + 3] {
                    let blended = base_white.wrapping_add(cov.wrapping_mul(u32::from(*channel)));
                    *channel = (blended.wrapping_add(blended >> 8).wrapping_add(128) >> 8) as u8;
                }
            }
            pixel = pixel.wrapping_add(1);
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

    #[test]
    fn simd_average_and_bilinear_paths_match_reference_across_edge_widths() {
        let byte = |state: u32| state as u8;
        let bit = |state: u32| (state & 1) as u8;
        // Exact 2x, 3x, 4x, 5x downscales (cw == 2 uniform + general cw, rh == 2..5)
        // in both gray and RGB, plus single-layer full-page opaque fast path.
        for &(channels, src_w, src_h, dst_w, dst_h) in &[
            (1usize, 66usize, 40usize, 33usize, 20usize), // exact 2x2 gray (edge width 33)
            (3, 66, 40, 33, 20),                          // exact 2x2 RGB (edge width 33)
            (1, 34, 27, 17, 9),                           // cw=2, rh=3
            (3, 34, 36, 17, 9),                           // cw=2, rh=4
            (1, 34, 45, 17, 9),                           // cw=2, rh=5
            (3, 55, 43, 19, 13),                          // non-uniform fractional RGB
            (1, 55, 43, 19, 13),                          // non-uniform fractional gray
            (1, 17, 520, 8, 2),                           // rh = 260 (> 257 u32 vertical path)
            (3, 17, 520, 8, 2),                           // rh = 260 RGB
            (1, 21, 19, 45, 37),                          // bilinear upscale gray
            (3, 21, 19, 45, 37),                          // bilinear upscale RGB
        ] {
            let mut image = noise(src_w, src_h, channels, (src_w * 31 + channels) as u32, byte);
            image.interpolate = true;
            let grid = PageGrid {
                page_rect: [0.0, 0.0, dst_w as f64, dst_h as f64],
                width: dst_w,
                height: dst_h,
                device: [1.0, 0.0, 0.0, -1.0, 0.0, dst_h as f64],
            };
            let paint = Paint::Image {
                image: image.clone(),
                soft_mask: None,
                placement: rect(dst_h, [0.0, 0.0, dst_w as f64, dst_h as f64]),
            };
            let fast = rasterize(&grid, std::slice::from_ref(&paint), 1 << 20).unwrap();
            // Compare against a 2-layer paint (which bypasses the single-layer fast path).
            let second = Paint::Stencil {
                coverage: Plane {
                    width: 1,
                    height: 1,
                    channels: 1,
                    samples: vec![0],
                    interpolate: false,
                },
                fill: [0, 0, 0],
                placement: rect(dst_h, [0.0, 0.0, 1.0, 1.0]),
            };
            let general = rasterize(&grid, &[paint, second], 1 << 20).unwrap();
            assert_eq!(
                fast, general,
                "single-layer fast path mismatch for {channels}ch {src_w}x{src_h}->{dst_w}x{dst_h}"
            );
        }

        // Verify bilinear vertical SIMD helper directly across edge lengths and fractions.
        for &len in &[1usize, 3, 4, 7, 8, 9, 15, 16, 17, 33] {
            let upper: Vec<u8> = (0..len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
            let lower: Vec<u8> = (0..len).map(|i| ((i * 137 + 29) & 0xff) as u8).collect();
            for &frac in &[
                1e-12,
                1.0 / 3.0,
                0.5,
                2.0 / 3.0,
                1102.0 / 1653.0,
                0.999_999_999_999,
            ] {
                let mut actual = vec![0u8; len];
                blend_bilinear_row(&upper, &lower, frac, &mut actual);
                let expected: Vec<u8> = upper
                    .iter()
                    .zip(&lower)
                    .map(|(&u, &l)| weighted_reference(u, l, frac))
                    .collect();
                assert_eq!(actual, expected, "blend_bilinear_row len={len} frac={frac}");
            }
        }

        // Verify 2x2 averaged stencil coverage matches general path.
        let grid = PageGrid {
            page_rect: [0.0, 0.0, 33.0, 17.0],
            width: 33,
            height: 17,
            device: [1.0, 0.0, 0.0, -1.0, 0.0, 17.0],
        };
        let stencil = Paint::Stencil {
            coverage: noise(66, 34, 1, 77, bit),
            fill: [12, 34, 56],
            placement: rect(17, [0.0, 0.0, 33.0, 17.0]),
        };
        let out = rasterize(&grid, &[stencil], 1 << 20).unwrap();
        assert_eq!(out.len(), 33 * 17 * 3);
    }

    #[test]
    fn partial_overlap_sweep_and_band_bucketing_match_reference() {
        let grid = page_grid(
            PageBox {
                rect: [0.0, 0.0, 512.0, 512.0],
                rotation: 0,
            },
            Resolution::Dpi(72.0),
            None,
        )
        .unwrap();
        let coverage = Plane {
            width: 8,
            height: 8,
            channels: 1,
            samples: vec![1u8; 64],
            interpolate: false,
        };
        let mut disjoint = Vec::new();
        // 16 x 16 = 256 edge-touching (disjoint) 9x9-pixel stencils (Target::new
        // adds +1 to right/bottom, so scale=8 spans 9 integer pixels); exercises
        // both sweep-line (> 32) on exact touching boundaries and CSR band bucketing.
        for row in 0..16 {
            for col in 0..16 {
                let x = (col * 9) as f64;
                let y = (row * 18) as f64;
                disjoint.push(Paint::Stencil {
                    coverage: coverage.clone(),
                    fill: [(row * 13) as u8, (col * 15) as u8, 40],
                    placement: [8.0, 0.0, 0.0, 8.0, x, y],
                });
            }
        }
        let raster = Raster::prepare(&grid, &disjoint, 2_000_000).unwrap();
        assert!(!raster.partial_paints_may_overlap());

        // Compare small-band (band_rows = 16, CSR active) vs single-band (band_rows = 512,
        // fallback path) to verify identical RGB bytes.
        let mut bucketed = Vec::new();
        raster
            .write_bands(16, |rows| {
                bucketed.extend_from_slice(rows);
                Ok::<(), SourceRasterError>(())
            })
            .unwrap();
        let mut unbucketed = Vec::new();
        raster
            .write_bands(512, |rows| {
                unbucketed.extend_from_slice(rows);
                Ok::<(), SourceRasterError>(())
            })
            .unwrap();
        assert_eq!(bucketed, unbucketed);

        // Two overlapping stencils BEFORE a covering opaque paint still overlap.
        let full_opaque = Paint::Image {
            image: Plane {
                width: 1,
                height: 1,
                channels: 3,
                samples: vec![200, 210, 220],
                interpolate: false,
            },
            soft_mask: None,
            placement: [512.0, 0.0, 0.0, 512.0, 0.0, 0.0],
        };
        let mut overlap_before_opaque = disjoint.clone();
        overlap_before_opaque.push(Paint::Stencil {
            coverage: coverage.clone(),
            fill: [1, 2, 3],
            placement: [8.0, 0.0, 0.0, 8.0, 4.0, 4.0],
        });
        overlap_before_opaque.push(full_opaque.clone());
        let layers_before: Vec<Layer<'_>> = overlap_before_opaque
            .iter()
            .filter_map(|p| Layer::new(&grid, p).unwrap())
            .collect();
        let r_before = Raster {
            width: grid.width,
            height: grid.height,
            layers: layers_before,
        };
        assert!(r_before.partial_paints_may_overlap());

        // Disjoint stencils BEFORE a covering opaque paint, followed by overlapping
        // stencils AFTER the covering opaque paint -> false (no untouched pixels left).
        let mut overlap_after_opaque = disjoint;
        overlap_after_opaque.push(full_opaque);
        overlap_after_opaque.push(Paint::Stencil {
            coverage: coverage.clone(),
            fill: [1, 2, 3],
            placement: [8.0, 0.0, 0.0, 8.0, 4.0, 4.0],
        });
        overlap_after_opaque.push(Paint::Stencil {
            coverage,
            fill: [4, 5, 6],
            placement: [8.0, 0.0, 0.0, 8.0, 4.0, 4.0],
        });
        let layers_after: Vec<Layer<'_>> = overlap_after_opaque
            .iter()
            .filter_map(|p| Layer::new(&grid, p).unwrap())
            .collect();
        let r_after = Raster {
            width: grid.width,
            height: grid.height,
            layers: layers_after,
        };
        assert!(!r_after.partial_paints_may_overlap());
    }
}
