//! The reader's `Device` drawn into Direct2D command lists.
//!
//! Direct2D and WIC calls are COM calls on objects this thread owns; every
//! `unsafe` block below only passes live objects and in-bounds slices.
use hayro_interpret::encode::EncodedShadingType;
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::gradient::SvgGradientKind;
use hayro_interpret::hayro_syntax::Filter;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::kurbo::{Affine, BezPath, Cap, Join, PathEl, Point, Rect};
use hayro_interpret::pattern::Pattern;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, FillRule, Image, ImageData,
    ImageDrawProps, InterpreterCache, InterpreterSettings, LumaData, MaskType, Paint, SoftMask,
    StrokeProps, interpret_page,
};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Blend {
    /// Multiply through Direct2D's blend effect over what lies below.
    Effect,
    /// The mark goes below everything else, unblended.
    Under,
    /// Direct2D's "smaller value wins" drawing mode.
    Min,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pixels {
    /// 32 bit rows in a Direct2D bitmap.
    Bitmap,
    /// The picture's own format through WIC, JPEG files as they are.
    Wic,
}
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub blend: Blend,
    pub pixels: Pixels,
}

#[derive(Clone)]
enum Clip {
    Rect(Rect),
    Layer(Option<ID2D1Geometry>, f32, Option<ID2D1Brush>),
}
struct Frame {
    list: ID2D1CommandList,
    clips: Vec<Clip>,
}
enum Group {
    Nothing,
    Layer,
    Blend(BlendMode),
    Under,
    Min,
}

pub struct Draw {
    ctx: ID2D1DeviceContext2,
    factory: ID2D1Factory1,
    wic: IWICImagingFactory,
    pub choice: Choice,
    page: Rect,
    frames: Vec<Frame>,
    groups: Vec<Group>,
    under: Vec<ID2D1CommandList>,
    glyphs: HashMap<u128, Option<ID2D1PathGeometry1>>,
    pub notes: Vec<String>,
    /// Grey samples of the last one bit picture, for the pixel comparison.
    pub last_bits: Option<LumaData>,
}

fn v(p: Point) -> Vector2 {
    Vector2 {
        X: p.x as f32,
        Y: p.y as f32,
    }
}
fn m(a: Affine) -> Matrix3x2 {
    let [a, b, c, d, e, f] = a.as_coeffs().map(|n| n as f32);
    Matrix3x2 {
        M11: a,
        M12: b,
        M21: c,
        M22: d,
        M31: e,
        M32: f,
    }
}
fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x0 as f32,
        top: r.y0 as f32,
        right: r.x1 as f32,
        bottom: r.y1 as f32,
    }
}
fn color([r, g, b, a]: [f32; 4]) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}
const UNIT: Matrix3x2 = Matrix3x2 {
    M11: 1.0,
    M12: 0.0,
    M21: 0.0,
    M22: 1.0,
    M31: 0.0,
    M32: 0.0,
};

impl Draw {
    pub fn new(
        device: &ID2D1Device1,
        factory: &ID2D1Factory1,
        wic: &IWICImagingFactory,
        choice: Choice,
    ) -> Result<Self> {
        let ctx: ID2D1DeviceContext1 =
            unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        Ok(Self {
            ctx: ctx.cast()?,
            factory: factory.clone(),
            wic: wic.clone(),
            choice,
            page: Rect::ZERO,
            frames: Vec::new(),
            groups: Vec::new(),
            under: Vec::new(),
            glyphs: HashMap::new(),
            notes: Vec::new(),
            last_bits: None,
        })
    }

    /// One closed command list for the page, and its size in 1/96 inch.
    pub fn page(&mut self, page: &Page<'_>) -> Result<(ID2D1CommandList, D2D_SIZE_F)> {
        self.glyphs.clear();
        self.notes.clear();
        let (w, h) = page.render_dimensions();
        let scale = 96.0 / 72.0;
        self.page = Rect::new(0.0, 0.0, f64::from(w) * scale, f64::from(h) * scale);
        let to_page = Affine::scale(scale) * Affine::new(page.initial_transform(true).as_coeffs());
        unsafe { self.ctx.BeginDraw() };
        self.open(Vec::new())?;
        let mut context = Context::new(
            to_page,
            self.page,
            &InterpreterCache::new(),
            page.xref(),
            InterpreterSettings::default(),
        );
        interpret_page(page, &mut context, self);
        let mut list = self.close()?;
        if !self.under.is_empty() {
            self.open(Vec::new())?;
            for below in std::mem::take(&mut self.under) {
                self.image(&below.cast()?);
            }
            self.image(&list.cast()?);
            list = self.close()?;
        }
        unsafe { self.ctx.EndDraw(None, None)? };
        Ok((
            list,
            D2D_SIZE_F {
                width: self.page.width() as f32,
                height: self.page.height() as f32,
            },
        ))
    }

    /// A page with system font text, to see what real glyph runs become.
    pub fn glyph_page(&mut self) -> Result<(ID2D1CommandList, D2D_SIZE_F)> {
        use windows::Win32::Graphics::DirectWrite::*;
        use windows::core::w;
        self.page = Rect::new(0.0, 0.0, 794.0, 1123.0);
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let format = write.CreateTextFormat(
                w!("Arial"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.0,
                w!("en-us"),
            )?;
            self.ctx.BeginDraw();
            self.open(Vec::new())?;
            self.ctx.SetTransform(&UNIT);
            let brush = self
                .ctx
                .CreateSolidColorBrush(&color([0.0, 0.0, 0.0, 1.0]), None)?;
            let text: Vec<u16> = "Real glyph runs with a system font. "
                .repeat(60)
                .encode_utf16()
                .collect();
            let area = rect(self.page.inset(-60.0));
            self.ctx.DrawText(
                &text,
                &format,
                &area,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        let list = self.close()?;
        unsafe { self.ctx.EndDraw(None, None)? };
        Ok((
            list,
            D2D_SIZE_F {
                width: 794.0,
                height: 1123.0,
            },
        ))
    }

    fn open(&mut self, clips: Vec<Clip>) -> Result<()> {
        self.leave();
        let list = unsafe { self.ctx.CreateCommandList()? };
        self.frames.push(Frame { list, clips });
        self.enter();
        Ok(())
    }
    fn close(&mut self) -> Result<ID2D1CommandList> {
        self.leave();
        let frame = self.frames.pop().expect("an open command list");
        unsafe {
            self.ctx.SetTarget(None);
            frame.list.Close()?;
        }
        self.enter();
        Ok(frame.list)
    }
    /// Takes the clips of the current list off, before its target changes.
    fn leave(&self) {
        if let Some(frame) = self.frames.last() {
            for clip in frame.clips.iter().rev() {
                self.off(clip);
            }
        }
    }
    fn enter(&self) {
        if let Some(frame) = self.frames.last() {
            unsafe { self.ctx.SetTarget(&frame.list) };
            for clip in &frame.clips {
                self.on(clip);
            }
        }
    }
    fn on(&self, clip: &Clip) {
        unsafe {
            self.ctx.SetTransform(&UNIT);
            match clip {
                Clip::Rect(r) => self
                    .ctx
                    .PushAxisAlignedClip(&rect(*r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE),
                Clip::Layer(geometry, opacity, brush) => {
                    let mut layer = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: rect(self.page),
                        geometricMask: ManuallyDrop::new(geometry.clone()),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: UNIT,
                        opacity: *opacity,
                        opacityBrush: ManuallyDrop::new(brush.clone()),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    self.ctx.PushLayer(&layer, None);
                    ManuallyDrop::drop(&mut layer.geometricMask);
                    ManuallyDrop::drop(&mut layer.opacityBrush);
                }
            }
        }
    }
    fn off(&self, clip: &Clip) {
        unsafe {
            match clip {
                Clip::Rect(_) => self.ctx.PopAxisAlignedClip(),
                Clip::Layer(..) => self.ctx.PopLayer(),
            }
        }
    }
    fn push(&mut self, clip: Clip) {
        self.on(&clip);
        self.frames
            .last_mut()
            .expect("an open command list")
            .clips
            .push(clip);
    }
    fn pop(&mut self) {
        if let Some(clip) = self.frames.last_mut().and_then(|f| f.clips.pop()) {
            self.off(&clip);
        }
    }
    fn image(&self, image: &ID2D1Image) {
        unsafe {
            self.ctx.SetTransform(&UNIT);
            self.ctx.DrawImage(
                image,
                None,
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
        }
    }

    fn geometry(&self, path: &BezPath, rule: FillRule, filled: bool) -> Result<ID2D1PathGeometry1> {
        unsafe {
            let geometry = self.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.SetFillMode(if rule == FillRule::EvenOdd {
                D2D1_FILL_MODE_ALTERNATE
            } else {
                D2D1_FILL_MODE_WINDING
            });
            let begin = if filled {
                D2D1_FIGURE_BEGIN_FILLED
            } else {
                D2D1_FIGURE_BEGIN_HOLLOW
            };
            let (mut open, mut start) = (false, Point::ZERO);
            for element in path.elements() {
                if !open && !matches!(element, PathEl::MoveTo(_) | PathEl::ClosePath) {
                    sink.BeginFigure(v(start), begin);
                    open = true;
                }
                match *element {
                    PathEl::MoveTo(p) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            open = false;
                        }
                        start = p;
                    }
                    PathEl::LineTo(p) => sink.AddLine(v(p)),
                    PathEl::QuadTo(a, b) => {
                        sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                            point1: v(a),
                            point2: v(b),
                        })
                    }
                    PathEl::CurveTo(a, b, c) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: v(a),
                        point2: v(b),
                        point3: v(c),
                    }),
                    PathEl::ClosePath => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                    }
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            Ok(geometry)
        }
    }

    /// A brush for solid colours and simple gradients. `None`: draw through a clip.
    fn brush(&mut self, paint: &Paint<'_>, to_page: Affine) -> Result<Option<ID2D1Brush>> {
        let pattern = match paint {
            Paint::Color(c) => {
                let c = c.to_rgba().components();
                return Ok(Some(unsafe {
                    self.ctx.CreateSolidColorBrush(&color(c), None)?.cast()?
                }));
            }
            Paint::Pattern(p) => p,
        };
        let Pattern::Shading(shading) = &**pattern else {
            return Ok(None);
        };
        if shading.shading.clip_path.is_some() {
            return Ok(None);
        }
        let encoded = shading.encode();
        let EncodedShadingType::RadialAxial(gradient) = &encoded.shading_type else {
            return Ok(None);
        };
        let Some(svg) = gradient.as_svg_gradient(&encoded, 0.01) else {
            return Ok(None);
        };
        let stops: Vec<_> = svg
            .stops
            .iter()
            .map(|s| D2D1_GRADIENT_STOP {
                position: s.offset,
                color: color(s.color),
            })
            .collect();
        let how = D2D1_BRUSH_PROPERTIES {
            opacity: 1.0,
            transform: m(to_page.inverse() * svg.transform),
        };
        unsafe {
            let base: &ID2D1RenderTarget = &self.ctx;
            let stops =
                base.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            Ok(Some(match svg.kind {
                SvgGradientKind::Linear { start, end } => {
                    let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: v(start),
                        endPoint: v(end),
                    };
                    self.ctx
                        .CreateLinearGradientBrush(&line, Some(&how), &stops)?
                        .cast()?
                }
                SvgGradientKind::Radial {
                    start_center,
                    start_radius,
                    end_center,
                    end_radius,
                } => {
                    if start_radius > 0.0 {
                        return Ok(None);
                    }
                    let circle = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: v(end_center),
                        gradientOriginOffset: v((start_center - end_center).to_point()),
                        radiusX: end_radius,
                        radiusY: end_radius,
                    };
                    self.ctx
                        .CreateRadialGradientBrush(&circle, Some(&how), &stops)?
                        .cast()?
                }
            }))
        }
    }

    /// Fills everything inside the current clips with a pattern a brush cannot hold.
    fn flood<'a>(&mut self, paint: &Paint<'a>, area: Rect) -> Result<()> {
        let Paint::Pattern(pattern) = paint else {
            return Ok(());
        };
        let area = area.intersect(self.page);
        if area.is_zero_area() {
            return Ok(());
        }
        match &**pattern {
            Pattern::Shading(shading) => {
                self.notes.push("shading as our own 300 dpi picture".into());
                let clip = shading
                    .shading
                    .clip_path
                    .as_ref()
                    .map(|c| self.geometry(c, FillRule::NonZero, true))
                    .transpose()?;
                if let Some(clip) = &clip {
                    self.push(Clip::Layer(Some(clip.cast()?), 1.0, None));
                }
                let mut rows = Vec::new();
                let (w, h, place) =
                    shading
                        .encode()
                        .sample_texture(area, 300.0 / 96.0, |[r, g, b, a]| {
                            rows.extend([b * a, g * a, r * a, a].map(|n| (n * 255.0 + 0.5) as u8));
                        });
                self.bitmap(&rows, w, h, place)?;
                if clip.is_some() {
                    self.pop();
                }
            }
            Pattern::Tiling(tile) => {
                let seen = tile.matrix.inverse().transform_rect_bbox(area);
                let (sx, sy) = (f64::from(tile.x_step.abs()), f64::from(tile.y_step.abs()));
                let span = |lo: f64, hi: f64, a: f64, b: f64, s: f64| {
                    (((a - hi) / s).ceil() as i64, ((b - lo) / s).floor() as i64)
                };
                let (x0, x1) = span(tile.bbox.x0, tile.bbox.x1, seen.x0, seen.x1, sx);
                let (y0, y1) = span(tile.bbox.y0, tile.bbox.y1, seen.y0, seen.y1, sy);
                self.notes.push(format!(
                    "pattern drawn {} times as shapes",
                    (x1 - x0 + 1) * (y1 - y0 + 1)
                ));
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        tile.interpret(
                            self,
                            tile.matrix * Affine::translate((x as f64 * sx, y as f64 * sy)),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn fill<'a>(
        &mut self,
        geometry: &ID2D1PathGeometry1,
        bounds: Rect,
        to_page: Affine,
        paint: &Paint<'a>,
    ) -> Result<()> {
        if let Some(brush) = self.brush(paint, to_page)? {
            unsafe {
                self.ctx.SetTransform(&m(to_page));
                self.ctx.FillGeometry(geometry, &brush, None);
            }
            return Ok(());
        }
        let placed = unsafe {
            self.factory
                .CreateTransformedGeometry(geometry, &m(to_page))?
        };
        self.push(Clip::Layer(Some(placed.cast()?), 1.0, None));
        let done = self.flood(paint, to_page.transform_rect_bbox(bounds));
        self.pop();
        done
    }

    fn stroke(
        &mut self,
        geometry: &ID2D1PathGeometry1,
        bounds: Rect,
        to_page: Affine,
        paint: &Paint<'_>,
        s: &StrokeProps,
    ) -> Result<()> {
        // The thinnest line a printer can show: 1/600 inch.
        let factor = to_page.determinant().abs().sqrt() as f32;
        let width = s.line_width.max(96.0 / 600.0 / factor.max(1e-6));
        let cap = match s.line_cap {
            Cap::Butt => D2D1_CAP_STYLE_FLAT,
            Cap::Square => D2D1_CAP_STYLE_SQUARE,
            Cap::Round => D2D1_CAP_STYLE_ROUND,
        };
        let dashed = s.dash_array.iter().sum::<f32>() > 0.0;
        let style = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: cap,
            endCap: cap,
            dashCap: cap,
            lineJoin: match s.line_join {
                Join::Bevel => D2D1_LINE_JOIN_BEVEL,
                Join::Miter => D2D1_LINE_JOIN_MITER_OR_BEVEL,
                Join::Round => D2D1_LINE_JOIN_ROUND,
            },
            miterLimit: s.miter_limit.max(1.0),
            dashStyle: if dashed {
                D2D1_DASH_STYLE_CUSTOM
            } else {
                D2D1_DASH_STYLE_SOLID
            },
            dashOffset: s.dash_offset / width,
        };
        let dashes: Vec<f32> = s.dash_array.iter().map(|d| d / width).collect();
        unsafe {
            let base: &ID2D1Factory = &self.factory;
            let style = base.CreateStrokeStyle(&style, dashed.then_some(&dashes[..]))?;
            if let Some(brush) = self.brush(paint, to_page)? {
                self.ctx.SetTransform(&m(to_page));
                self.ctx.DrawGeometry(geometry, &brush, width, &style);
                return Ok(());
            }
            let outline = self.factory.CreatePathGeometry()?;
            let sink = outline.Open()?;
            geometry.Widen(width, &style, None, 0.1, &sink)?;
            sink.Close()?;
            let grown = bounds.inflate(f64::from(width), f64::from(width));
            self.fill(&outline, grown, to_page, paint)
        }
    }

    fn path(
        &mut self,
        path: &BezPath,
        to_page: Affine,
        paint: &Paint<'_>,
        mode: &DrawMode,
    ) -> Result<()> {
        use hayro_interpret::kurbo::Shape;
        let bounds = path.bounding_box();
        if let DrawMode::Fill(rule) | DrawMode::FillAndStroke(rule, _) = mode {
            let geometry = self.geometry(path, *rule, true)?;
            self.fill(&geometry, bounds, to_page, paint)?;
        }
        if let DrawMode::Stroke(s) | DrawMode::FillAndStroke(_, s) = mode {
            let geometry = self.geometry(path, FillRule::NonZero, false)?;
            self.stroke(&geometry, bounds, to_page, paint, s)?;
        }
        Ok(())
    }

    /// Premultiplied BGRA rows, cut where Direct2D's largest bitmap ends.
    fn bitmap(&mut self, rows: &[u8], w: u32, h: u32, place: Affine) -> Result<()> {
        let most = unsafe { self.ctx.GetMaximumBitmapSize() };
        let mut how = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        how.bitmapOptions = D2D1_BITMAP_OPTIONS_NONE;
        for y in (0..h).step_by(most as usize) {
            for x in (0..w).step_by(most as usize) {
                let size = D2D_SIZE_U {
                    width: (w - x).min(most),
                    height: (h - y).min(most),
                };
                let from = (y as usize * w as usize + x as usize) * 4;
                unsafe {
                    let bitmap = self.ctx.CreateBitmap(
                        size,
                        Some(rows[from..].as_ptr().cast()),
                        w * 4,
                        &how,
                    )?;
                    self.ctx
                        .SetTransform(&m(place * Affine::translate((f64::from(x), f64::from(y)))));
                    self.ctx.DrawBitmap(
                        &bitmap,
                        None,
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        None,
                        None,
                    );
                }
            }
        }
        Ok(())
    }

    fn wic_picture(&self, source: &IWICBitmapSource, place: Affine) -> Result<()> {
        unsafe {
            let picture = self.ctx.CreateImageSourceFromWic(
                source,
                D2D1_IMAGE_SOURCE_LOADING_OPTIONS_NONE,
                D2D1_ALPHA_MODE_IGNORE,
            )?;
            self.ctx.SetTransform(&m(place));
            self.ctx.DrawImage(
                &picture,
                None,
                None,
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
        }
        Ok(())
    }

    fn picture(&mut self, image: &Image<'_, '_>, place: Affine) -> Result<()> {
        let one_bit = image
            .stream()
            .dict()
            .get::<u32>(b"BitsPerComponent".as_slice())
            == Some(1);
        let mut held = None;
        match image {
            Image::Stencil(s) => {
                s.with_stencil(|luma, paint| held = Some((luma, paint.clone())), None)
            }
            Image::Raster(r) => {
                let mut got = None;
                r.with_rgba(|data, alpha| got = Some((data, alpha)), None);
                let Some((data, alpha)) = got else {
                    self.notes.push("picture not decoded".into());
                    return Ok(());
                };
                return self.raster(image, data, alpha, one_bit, place);
            }
        }
        let Some((luma, paint)) = held else {
            return Ok(());
        };
        let Paint::Color(c) = paint else {
            self.notes.push("stencil with a pattern left out".into());
            return Ok(());
        };
        let [r, g, b, a] = c.to_rgba().components();
        let rows: Vec<u8> = luma
            .data
            .iter()
            .flat_map(|&mask| {
                let a = a * f32::from(mask);
                [b * a, g * a, r * a, a].map(|n| (n + 0.5) as u8)
            })
            .collect();
        let (sx, sy) = luma.scale_factors;
        self.bitmap(
            &rows,
            luma.width,
            luma.height,
            place * Affine::scale_non_uniform(f64::from(sx), f64::from(sy)),
        )
    }

    fn raster(
        &mut self,
        image: &Image<'_, '_>,
        data: ImageData,
        alpha: Option<LumaData>,
        one_bit: bool,
        place: Affine,
    ) -> Result<()> {
        let (w, h) = (data.width(), data.height());
        let (sx, sy) = data.scale_factors();
        let place = place * Affine::scale_non_uniform(f64::from(sx), f64::from(sy));
        if let (true, ImageData::Luma(l)) = (one_bit, &data) {
            self.last_bits = Some(l.clone());
        }
        let below = self.choice.blend == Blend::Under && one_bit;
        if self.choice.pixels == Pixels::Wic && alpha.is_none() && !below {
            if image.stream().filters().as_slice() == [Filter::DctDecode] {
                let raw = image.stream().raw_data();
                let stream =
                    unsafe { SHCreateMemStream(Some(&raw)) }.expect("memory for a JPEG file");
                let frame = unsafe {
                    self.wic
                        .CreateDecoderFromStream(
                            &stream,
                            std::ptr::null(),
                            WICDecodeMetadataCacheOnDemand,
                        )?
                        .GetFrame(0)?
                };
                self.notes.push("JPEG file handed over".into());
                return self.wic_picture(&frame.cast()?, place);
            }
            let (format, stride, rows) = match data {
                ImageData::Luma(l) if one_bit => {
                    let stride = w.div_ceil(8);
                    let mut bits = vec![0u8; (stride * h) as usize];
                    for (y, row) in l.data.chunks_exact(w as usize).enumerate() {
                        for (x, &p) in row.iter().enumerate() {
                            bits[y * stride as usize + x / 8] |= (p >> 7) << (7 - x % 8);
                        }
                    }
                    (GUID_WICPixelFormatBlackWhite, stride, bits)
                }
                ImageData::Luma(l) => (GUID_WICPixelFormat8bppGray, w, l.data),
                ImageData::Rgb(r) => (GUID_WICPixelFormat24bppRGB, w * 3, r.data),
            };
            let bitmap = unsafe {
                self.wic
                    .CreateBitmapFromMemory(w, h, &format, stride, &rows)?
            };
            return self.wic_picture(&bitmap.cast()?, place);
        }
        let count = w as usize * h as usize;
        let mut rows = Vec::with_capacity(count * 4);
        for i in 0..count {
            let [r, g, b] = match &data {
                ImageData::Rgb(d) => [d.data[i * 3], d.data[i * 3 + 1], d.data[i * 3 + 2]],
                ImageData::Luma(d) => [d.data[i]; 3],
            };
            if below {
                rows.extend([0, 0, 0, 255 - r]);
                continue;
            }
            let a = alpha.as_ref().map_or(255, |a| {
                let x = (i as u32 % w) as u64 * u64::from(a.width) / u64::from(w);
                let y = (i as u32 / w) as u64 * u64::from(a.height) / u64::from(h);
                a.data[(y * u64::from(a.width) + x) as usize]
            });
            let times = |c: u8| ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
            rows.extend([times(b), times(g), times(r), a]);
        }
        self.bitmap(&rows, w, h, place)
    }

    fn mask<'a>(&mut self, mask: &SoftMask<'a>) -> Result<ID2D1Brush> {
        self.open(Vec::new())?;
        let light = matches!(mask.mask_type(), MaskType::Luminosity);
        if light {
            let c = mask.background_color().to_rgba().components();
            unsafe {
                let brush = self.ctx.CreateSolidColorBrush(&color(c), None)?;
                self.ctx.SetTransform(&UNIT);
                self.ctx.FillRectangle(&rect(self.page), &brush);
            }
        }
        mask.interpret(self);
        let mut image: ID2D1Image = self.close()?.cast()?;
        unsafe {
            if light {
                let effect = self.ctx.CreateEffect(&CLSID_D2D1LuminanceToAlpha)?;
                effect.SetInput(0, &image, true);
                image = effect.GetOutput()?;
            }
            let how = D2D1_IMAGE_BRUSH_PROPERTIES {
                sourceRectangle: rect(self.page),
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            self.ctx.CreateImageBrush(&image, &how, None)?.cast()
        }
    }

    fn begin_group<'a>(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend: BlendMode,
    ) -> Result<()> {
        let brush = mask.map(|m| self.mask(&m)).transpose()?;
        let layer = (opacity < 1.0 || brush.is_some()).then(|| Clip::Layer(None, opacity, brush));
        let clips = self
            .frames
            .last()
            .map(|f| f.clips.clone())
            .unwrap_or_default();
        let group = match (blend, self.choice.blend) {
            (BlendMode::Normal, _) if layer.is_some() => Group::Layer,
            (BlendMode::Normal, _) => Group::Nothing,
            (BlendMode::Multiply, Blend::Under) => {
                self.open(clips)?;
                Group::Under
            }
            (BlendMode::Multiply | BlendMode::Darken, Blend::Min) => {
                unsafe { self.ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_MIN) };
                Group::Min
            }
            _ => {
                self.open(clips)?;
                Group::Blend(blend)
            }
        };
        if let Some(layer) = layer {
            self.push(layer);
            if !matches!(group, Group::Layer) {
                self.notes
                    .push("mask or opacity together with a blend mode".into());
            }
        }
        self.groups.push(group);
        Ok(())
    }

    fn end_group(&mut self) -> Result<()> {
        match self.groups.pop() {
            None | Some(Group::Nothing) => {}
            Some(Group::Layer) => self.pop(),
            Some(Group::Min) => unsafe {
                self.ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER)
            },
            Some(Group::Under) => {
                let list = self.close()?;
                self.under.push(list);
            }
            Some(Group::Blend(mode)) => {
                let top = self.close()?;
                let clips = self
                    .frames
                    .last()
                    .map(|f| f.clips.clone())
                    .unwrap_or_default();
                let bottom = self.close()?;
                self.notes
                    .push(format!("{mode:?} through the blend effect"));
                unsafe {
                    let effect = self.ctx.CreateEffect(&CLSID_D2D1Blend)?;
                    effect.SetInput(0, &bottom, true);
                    effect.SetInput(1, &top, true);
                    let value = blend_number(mode).to_ne_bytes();
                    effect.SetValue(
                        D2D1_BLEND_PROP_MODE.0 as u32,
                        D2D1_PROPERTY_TYPE_ENUM,
                        &value,
                    )?;
                    self.open(Vec::new())?;
                    self.image(&effect.GetOutput()?);
                }
                self.frames.last_mut().expect("an open command list").clips = clips;
                self.enter();
            }
        }
        Ok(())
    }

    fn blended<'a>(
        &mut self,
        mask: Option<SoftMask<'a>>,
        blend: BlendMode,
        draw: impl FnOnce(&mut Self) -> Result<()>,
    ) {
        let grouped = mask.is_some() || blend != BlendMode::Normal;
        if grouped {
            self.note(|s| s.begin_group(1.0, mask, blend));
        }
        self.note(draw);
        if grouped {
            self.note(Self::end_group);
        }
    }
    fn note(&mut self, work: impl FnOnce(&mut Self) -> Result<()>) {
        if let Err(error) = work(self) {
            self.notes.push(format!("ERROR {error}"));
        }
    }
}

fn blend_number(mode: BlendMode) -> u32 {
    let mode = match mode {
        BlendMode::Normal | BlendMode::Multiply => D2D1_BLEND_MODE_MULTIPLY,
        BlendMode::Screen => D2D1_BLEND_MODE_SCREEN,
        BlendMode::Overlay => D2D1_BLEND_MODE_OVERLAY,
        BlendMode::Darken => D2D1_BLEND_MODE_DARKEN,
        BlendMode::Lighten => D2D1_BLEND_MODE_LIGHTEN,
        BlendMode::ColorDodge => D2D1_BLEND_MODE_COLOR_DODGE,
        BlendMode::ColorBurn => D2D1_BLEND_MODE_COLOR_BURN,
        BlendMode::HardLight => D2D1_BLEND_MODE_HARD_LIGHT,
        BlendMode::SoftLight => D2D1_BLEND_MODE_SOFT_LIGHT,
        BlendMode::Difference => D2D1_BLEND_MODE_DIFFERENCE,
        BlendMode::Exclusion => D2D1_BLEND_MODE_EXCLUSION,
        BlendMode::Hue => D2D1_BLEND_MODE_HUE,
        BlendMode::Saturation => D2D1_BLEND_MODE_SATURATION,
        BlendMode::Color => D2D1_BLEND_MODE_COLOR,
        BlendMode::Luminosity => D2D1_BLEND_MODE_LUMINOSITY,
    };
    mode.0 as u32
}

impl<'a> Device<'a> for Draw {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        self.blended(props.soft_mask, props.blend_mode, |s| {
            s.path(path, props.transform, &props.paint, mode)
        });
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        match self
            .geometry(&clip.path, clip.fill, true)
            .and_then(|g| g.cast())
        {
            Ok(geometry) => self.push(Clip::Layer(Some(geometry), 1.0, None)),
            Err(error) => {
                self.notes.push(format!("ERROR clip {error}"));
                self.push(Clip::Rect(self.page));
            }
        }
    }
    fn push_clip_rect(&mut self, r: &Rect) {
        self.push(Clip::Rect(*r));
    }
    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend: BlendMode,
        _: bool,
        _: bool,
    ) {
        self.note(|s| s.begin_group(opacity, mask, blend));
    }
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        self.blended(props.soft_mask.clone(), props.blend_mode, |s| {
            for glyph in run.glyphs() {
                let place = glyph.transform();
                match &**glyph {
                    Glyph::Outline(outline) => {
                        if !matches!(mode, DrawMode::Fill(_))
                            || !matches!(props.paint, Paint::Color(_))
                        {
                            s.path(
                                &(place * outline.outline()),
                                props.transform,
                                &props.paint,
                                mode,
                            )?;
                            continue;
                        }
                        let key = outline.identifier().glyph_key();
                        if !s.glyphs.contains_key(&key) {
                            let path = outline.outline();
                            let shape = (!path.elements().is_empty())
                                .then(|| s.geometry(&path, FillRule::NonZero, true))
                                .transpose()?;
                            s.glyphs.insert(key, shape);
                        }
                        if let Some(shape) = s.glyphs[&key].clone() {
                            s.fill(&shape, Rect::ZERO, props.transform * place, &props.paint)?;
                        }
                    }
                    Glyph::Type3(drawn) => drawn.interpret(s, props.transform, place, &props.paint),
                }
            }
            Ok(())
        });
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.blended(props.soft_mask, props.blend_mode, |s| {
            s.picture(&image, props.transform)
        });
    }
    fn pop_clip(&mut self) {
        self.pop();
    }
    fn pop_transparency_group(&mut self) {
        self.note(Self::end_group);
    }
    fn needs_invisible_text(&self) -> bool {
        false
    }
}
