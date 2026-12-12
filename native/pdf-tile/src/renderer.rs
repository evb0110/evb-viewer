//! Custom `hayro_interpret::Device` implementation mirroring `hayro` 0.10.0
//! with tile-ROI image cropping, bounded decoded-image caching, packed 1-bit
//! bilevel fast paths, cached glyph rasterization, and off-tile culling.

use std::cell::RefCell;
use std::f64::consts::SQRT_2;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::sync::Arc;

use hayro::hayro_interpret::encode::{texture_dimensions, EncodedShadingType};
use hayro::hayro_interpret::font::{Glyph, GlyphRun, HintingCache, OutlineGlyph};
use hayro::hayro_interpret::gradient::SvgGradientKind;
use hayro::hayro_interpret::hayro_cmap::WritingMode;
use hayro::hayro_interpret::pattern::{Pattern, TilingPattern};
use hayro::hayro_interpret::util::{x_y_advances, RectExt};
use hayro::hayro_interpret::{
    interpret_page, BlendMode, CacheKey, ClipPath, Context, Device, DrawMode, DrawProps, FillRule,
    ImageDrawProps, InterpreterCache, InterpreterSettings, LumaData, MaskType, Paint, SoftMask,
    StrokeProps,
};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{self, Affine, BezPath, PathEl, Point, Rect, Shape};
use hayro::vello_cpu::color::palette::css::{BLACK, TRANSPARENT};
use hayro::vello_cpu::color::{AlphaColor, DynamicColor, Srgb};
use hayro::vello_cpu::peniko::{
    self, ColorStop, Compose, Fill, Gradient, ImageAlphaType, ImageQuality, ImageSampler, Mix,
};
use hayro::vello_cpu::{
    Image, ImageSource, Mask, PaintType, PixelMetadata, Pixmap, RasterizerSettings, RenderContext,
    RenderSettings as VelloRenderSettings, Resources, TargetInit, Tint, TintMode,
};

use crate::image_cache::{
    CachedImageData, FastHashMap, ImageCache, PageImageMetadata, PredecodedFlate,
};
use crate::resample::{
    render_luma8_roi_rgba, render_packed_1bit_roi_opaque_rgba, render_rgb8_roi_rgba,
    render_solid_alpha_roi_rgba,
};

const MIN_HINTING_PPEM: f64 = 4.0;
const MAX_HINTING_PPEM: f64 = 128.0;
const MIN_DASH_PERIOD: f32 = 0.1;
const SUBPIXEL_STEPS: f64 = 4.0;
const MAX_CACHED_GLYPH_SIZE: f64 = 128.0;
/// Cap retained rasterized glyph bitmaps per page slice to 8 MiB.
const MAX_GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;

type CachedOutlineEntry = Option<(Rc<BezPath>, Rect)>;
type OutlineCache = FastHashMap<(u128, u32), CachedOutlineEntry>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    glyph: u128,
    hinted: bool,
    linear: [u64; 4],
    subpixel: u8,
}

struct CachedGlyph {
    pixmap: Arc<Pixmap>,
    x: i32,
    y: i32,
}

struct GlyphCache {
    entries: FastHashMap<GlyphKey, Option<Arc<CachedGlyph>>>,
    bytes: usize,
    scratch_ctx: Option<RenderContext>,
    scratch_resources: Resources,
}

impl GlyphCache {
    fn new() -> Self {
        Self {
            entries: FastHashMap::default(),
            bytes: 0,
            scratch_ctx: None,
            scratch_resources: Resources::new(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.scratch_ctx = None;
    }

    fn rasterize(&mut self, outline: &BezPath, transform: Affine) -> Option<Option<CachedGlyph>> {
        let path = transform * outline.clone();
        let bbox = path.bounding_box();
        if bbox.width() > MAX_CACHED_GLYPH_SIZE || bbox.height() > MAX_CACHED_GLYPH_SIZE {
            return None;
        }
        if bbox.is_zero_area() {
            return Some(None);
        }

        let x0 = bbox.x0.floor();
        let y0 = bbox.y0.floor();
        let width_f = bbox.x1.ceil() - x0;
        let height_f = bbox.y1.ceil() - y0;
        if !(width_f >= 1.0 && height_f >= 1.0 && width_f <= 256.0 && height_f <= 256.0) {
            return None;
        }
        let width = width_f as u16;
        let height = height_f as u16;

        let ctx = match self.scratch_ctx.as_mut() {
            Some(ctx) => {
                if ctx.width() == width && ctx.height() == height {
                    ctx.reset();
                } else {
                    ctx.reset_and_resize(width, height);
                }
                ctx
            }
            None => self.scratch_ctx.insert(RenderContext::new_with(
                width,
                height,
                VelloRenderSettings {
                    num_threads: 0,
                    ..VelloRenderSettings::default()
                },
            )),
        };

        let shifted = Affine::translate((-x0, -y0)) * path;
        ctx.set_fill_rule(Fill::NonZero);
        ctx.set_transform(Affine::IDENTITY);
        ctx.set_paint_transform(Affine::IDENTITY);
        ctx.set_paint(BLACK);
        ctx.fill_path(&shifted);
        ctx.flush();

        let mut pixmap = Pixmap::new(width, height);
        ctx.render_with(
            &mut pixmap,
            &mut self.scratch_resources,
            RasterizerSettings {
                target_init: TargetInit::Clear(TRANSPARENT),
                ..RasterizerSettings::default()
            },
        );
        ctx.reset();
        pixmap.set_may_have_transparency(true);

        Some(Some(CachedGlyph {
            pixmap: Arc::new(pixmap),
            x: x0 as i32,
            y: y0 as i32,
        }))
    }
}

/// Per-page retained caches shared across tiles of a `SinglePageSlice`.
pub(crate) struct TileRenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    hinting_cache: HintingCache,
    outline_cache: RefCell<OutlineCache>,
    glyph_cache: RefCell<GlyphCache>,
    pub(crate) image_cache: RefCell<ImageCache>,
    page_meta: PageImageMetadata,
}

impl<'a> TileRenderCache<'a> {
    pub(crate) fn new(page_meta: PageImageMetadata, predecoded: Vec<PredecodedFlate>) -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            hinting_cache: HintingCache::new(),
            outline_cache: RefCell::new(FastHashMap::default()),
            glyph_cache: RefCell::new(GlyphCache::new()),
            image_cache: RefCell::new(ImageCache::new(predecoded)),
            page_meta,
        }
    }

    /// Clear scale-dependent glyph/outline caches on multi-scale zoom sweeps while
    /// keeping the decoded source image cache warm.
    pub(crate) fn clear_scale_caches(&mut self) {
        self.outline_cache.borrow_mut().clear();
        self.glyph_cache.borrow_mut().clear();
        self.hinting_cache = HintingCache::new();
    }
}

/// Settings for `render_page_into`.
#[derive(Clone, Copy)]
pub(crate) struct TileRenderSettings {
    pub force_image_interpolation: bool,
    pub aliasing_threshold: Option<u8>,
    pub hinting: bool,
    pub glyph_caching: bool,
}

impl Default for TileRenderSettings {
    fn default() -> Self {
        Self {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
        }
    }
}

/// Render `page` into `ctx` under `transform`, using `cache` for fonts, glyphs, and images.
pub(crate) fn render_page_into<'a>(
    page: &'a Page<'a>,
    cache: &TileRenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &TileRenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
) {
    let target = Rect::new(0.0, 0.0, f64::from(ctx.width()), f64::from(ctx.height()));
    let mut state = Context::new(
        transform,
        target,
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );
    ctx.take_current_state();
    ctx.reset_mask();
    ctx.reset_filter_effect();
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);

    let mut device = TileRenderer::new(ctx, cache, *render_settings, false);

    let crop_box = page.intersected_crop_box().to_kurbo();
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let axis_aligned = (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0);
    let mapped_crop_box = transform
        .transform_rect_bbox(crop_box)
        .inflate(1.0 / 256.0, 1.0 / 256.0);
    let clip_crop_box = !axis_aligned || !mapped_crop_box.contains_rect(target);

    if clip_crop_box {
        device.ctx.set_transform(transform);
        device.ctx.push_clip_rect(&crop_box);
    }

    interpret_page(page, &mut state, &mut device);

    if clip_crop_box {
        device.pop_clip();
    }
}

struct TileRenderer<'r, 'a> {
    cache: &'r TileRenderCache<'a>,
    settings: TileRenderSettings,
    ctx: &'r mut RenderContext,
    inside_pattern: bool,
    soft_mask_cache: FastHashMap<u128, Mask>,
    in_type3_glyph: bool,
    is_nested: bool,
    draw_ordinal: u32,
}

impl<'r, 'a> TileRenderer<'r, 'a> {
    fn new(
        ctx: &'r mut RenderContext,
        cache: &'r TileRenderCache<'a>,
        settings: TileRenderSettings,
        is_nested: bool,
    ) -> Self {
        Self {
            cache,
            settings,
            ctx,
            inside_pattern: false,
            soft_mask_cache: FastHashMap::default(),
            in_type3_glyph: false,
            is_nested,
            draw_ordinal: 0,
        }
    }

    #[inline]
    fn target_rect(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            f64::from(self.ctx.width()),
            f64::from(self.ctx.height()),
        )
    }

    #[inline]
    fn misses_target(&self, bbox: Rect) -> bool {
        !bbox.overlaps(self.target_rect())
    }

    fn child_context(&self, width: u16, height: u16) -> RenderContext {
        let mut ctx =
            RenderContext::new_with(width, height, derive_settings(self.ctx.render_settings()));
        ctx.set_aliasing_threshold(self.settings.aliasing_threshold);
        ctx
    }

    fn apply_draw_props(&mut self, props: &DrawProps<'a>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }

    fn apply_image_props(&mut self, props: &ImageDrawProps<'a>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }

    // -------------------------------------------------------------------------
    // Clipping
    // -------------------------------------------------------------------------

    fn push_clip_path_inner(&mut self, clip_path: &BezPath, fill: FillRule) {
        let old_transform = *self.ctx.transform();
        self.ctx.set_fill_rule(convert_fill_rule(fill));
        self.ctx.set_transform(Affine::IDENTITY);
        self.ctx.push_clip_path(clip_path);
        self.ctx.set_transform(old_transform);
    }

    fn push_clip_path_impl(&mut self, clip_path: &ClipPath) {
        self.push_clip_path_inner(&clip_path.path, clip_path.fill);
    }

    fn push_clip_rect_impl(&mut self, rect: &Rect) {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.ctx.set_transform(Affine::IDENTITY);
        self.ctx.push_clip_rect(rect);
    }

    fn pop_clip_impl(&mut self) {
        self.ctx.pop_clip();
    }

    // -------------------------------------------------------------------------
    // Soft masks & transparency groups
    // -------------------------------------------------------------------------

    fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'a>>) {
        let settings = *self.ctx.render_settings();
        let cache = self.cache;
        let render_settings = self.settings;
        let mask = mask.map(|m| {
            let width = self.ctx.width();
            let height = self.ctx.height();
            self.soft_mask_cache
                .entry(m.cache_key())
                .or_insert_with(|| {
                    draw_soft_mask(m, settings, width, height, cache, render_settings)
                })
                .clone()
        });

        if let Some(mask) = mask {
            self.ctx.set_mask(mask);
        } else {
            self.ctx.reset_mask();
        }
    }

    fn push_transparency_group_impl(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
    ) {
        let settings = *self.ctx.render_settings();
        let cache = self.cache;
        let render_settings = self.settings;
        self.ctx.push_layer(
            None,
            Some(convert_blend_mode(blend_mode)),
            Some(opacity),
            mask.map(|m| {
                let width = self.ctx.width();
                let height = self.ctx.height();
                self.soft_mask_cache
                    .entry(m.cache_key())
                    .or_insert_with(|| {
                        draw_soft_mask(&m, settings, width, height, cache, render_settings)
                    })
                    .clone()
            }),
            None,
        );
    }

    fn pop_transparency_group_impl(&mut self) {
        self.ctx.pop_layer();
    }

    // -------------------------------------------------------------------------
    // Paint & tiling
    // -------------------------------------------------------------------------

    #[must_use]
    fn set_paint(
        &mut self,
        paint: &Paint<'a>,
        path_bbox: impl Fn() -> Rect,
        is_stroke: bool,
    ) -> Option<BezPath> {
        let mut paint_transform = Affine::IDENTITY;
        let mut clip_path = None;

        let paint: PaintType = match paint.clone() {
            Paint::Color(c) => {
                let c = c.to_rgba().to_rgba8();
                AlphaColor::from_rgba8(c[0], c[1], c[2], c[3]).into()
            }
            Paint::Pattern(p) => {
                let path_transform = self.ctx.transform();
                let bbox = {
                    let mut bbox = path_transform.transform_rect_bbox(path_bbox());
                    if is_stroke {
                        let (a1, a2) = x_y_advances(path_transform);
                        let factor = a1.length().max(a2.length()) * self.ctx.stroke().width;
                        bbox = bbox.inflate(factor, factor);
                    }
                    bbox.intersect(self.target_rect())
                };

                match *p {
                    Pattern::Shading(s) => {
                        const NATIVE_GRADIENT_TOLERANCE: f32 = 0.01;

                        clip_path = s.shading.clip_path.clone();
                        let encoded = s.encode();

                        if let EncodedShadingType::RadialAxial(gradient) = &encoded.shading_type {
                            if let Some(native) =
                                gradient.as_svg_gradient(&encoded, NATIVE_GRADIENT_TOLERANCE)
                            {
                                paint_transform = path_transform.inverse() * native.transform;
                                let stops = native
                                    .stops
                                    .iter()
                                    .map(|stop| ColorStop {
                                        offset: stop.offset,
                                        color: DynamicColor::from_alpha_color(
                                            AlphaColor::<Srgb>::new(stop.color),
                                        ),
                                    })
                                    .collect::<Vec<_>>();

                                let gradient = match native.kind {
                                    SvgGradientKind::Linear { start, end } => {
                                        Gradient::new_linear(start, end)
                                    }
                                    SvgGradientKind::Radial {
                                        start_center,
                                        start_radius,
                                        end_center,
                                        end_radius,
                                    } => Gradient::new_two_point_radial(
                                        start_center,
                                        start_radius,
                                        end_center,
                                        end_radius,
                                    ),
                                }
                                .with_extend(peniko::Extend::Pad)
                                .with_stops(stops.as_slice());

                                PaintType::Gradient(gradient)
                            } else {
                                let (image, transform) = sample_shading_texture(&encoded, bbox);
                                paint_transform = path_transform.inverse() * transform;
                                PaintType::Image(image)
                            }
                        } else {
                            let (image, transform) = sample_shading_texture(&encoded, bbox);
                            paint_transform = path_transform.inverse() * transform;
                            PaintType::Image(image)
                        }
                    }
                    Pattern::Tiling(t) => {
                        let (image, transform) = self.tiling_paint(&t, bbox);
                        paint_transform = path_transform.inverse() * transform;
                        PaintType::Image(image)
                    }
                }
            }
        };

        self.ctx.set_paint_transform(paint_transform);
        self.ctx.set_paint(paint);
        clip_path
    }

    fn tiling_paint(&self, t: &TilingPattern<'a>, area: Rect) -> (Image, Affine) {
        let area = t.matrix.inverse().transform_rect_bbox(area);
        let (x_advance, y_advance) = x_y_advances(&t.matrix);
        let x = TileAxis::new(
            x_advance.length(),
            t.bbox.x0..t.bbox.x1,
            t.x_step,
            area.x0..area.x1,
        );
        let y = TileAxis::new(
            y_advance.length(),
            t.bbox.y0..t.bbox.y1,
            t.y_step,
            area.y0..area.y1,
        );

        let image = Image {
            image: ImageSource::Pixmap(Arc::new(self.render_tiling(t, &x, &y))),
            sampler: ImageSampler {
                x_extend: x.extend,
                y_extend: y.extend,
                quality: if self.settings.aliasing_threshold.is_some() {
                    ImageQuality::Low
                } else {
                    ImageQuality::Medium
                },
                alpha: t.opacity,
            },
        };
        let transform = t.matrix
            * Affine::translate((x.start, y.start))
            * Affine::scale_non_uniform(1.0 / x.scale, 1.0 / y.scale);

        (image, transform)
    }

    fn render_tiling(&self, t: &TilingPattern<'a>, x: &TileAxis, y: &TileAxis) -> Pixmap {
        let to_texture =
            Affine::scale_non_uniform(x.scale, y.scale) * Affine::translate((-x.start, -y.start));
        let mut ctx = self.child_context(x.size, y.size);
        let mut renderer = TileRenderer::new(&mut ctx, self.cache, self.settings, true);
        renderer.inside_pattern = true;

        for j in y.copies.clone() {
            for i in x.copies.clone() {
                let offset = Affine::translate((f64::from(i) * x.step, f64::from(j) * y.step));
                t.interpret(&mut renderer, to_texture * offset);
            }
        }

        let mut pixmap = Pixmap::new(x.size, y.size);
        ctx.flush();
        ctx.render(&mut pixmap, &mut Resources::default());
        pixmap
    }

    // -------------------------------------------------------------------------
    // Paths & rectangles
    // -------------------------------------------------------------------------

    fn set_stroke_properties(&mut self, stroke_props: &StrokeProps, is_text: bool) {
        let threshold = if is_text { 0.25 } else { 1.0 };
        let min_factor = max_factor(self.ctx.transform());
        let mut line_width = stroke_props.line_width.max(0.01 / min_factor);
        let transformed_width = line_width * min_factor;

        if transformed_width < threshold && !self.inside_pattern {
            line_width /= transformed_width;
            line_width *= threshold;
        }

        let is_thin = transformed_width <= 1.0;
        let cap = match stroke_props.line_cap {
            kurbo::Cap::Round if is_thin => kurbo::Cap::Square,
            cap => cap,
        };
        let join = match stroke_props.line_join {
            kurbo::Join::Round if is_thin => kurbo::Join::Bevel,
            join => join,
        };

        let dash_period: f32 = stroke_props.dash_array.iter().map(|n| n.abs()).sum();
        let dash_pattern = if dash_period * min_factor >= MIN_DASH_PERIOD {
            stroke_props
                .dash_array
                .iter()
                .map(|n| f64::from(*n))
                .collect()
        } else {
            kurbo::Dashes::new()
        };

        let stroke = kurbo::Stroke {
            width: f64::from(line_width),
            join,
            miter_limit: f64::from(stroke_props.miter_limit),
            start_cap: cap,
            end_cap: cap,
            dash_pattern,
            dash_offset: f64::from(stroke_props.dash_offset),
        };
        self.ctx.set_stroke(stroke);
    }

    fn stroke_path(
        &mut self,
        path: &BezPath,
        props: DrawProps<'a>,
        stroke_props: &StrokeProps,
        is_text: bool,
    ) {
        self.apply_draw_props(&props);
        self.set_stroke_properties(stroke_props, is_text);

        let stroke = self.ctx.stroke();
        let extent = stroke.width / 2.0 * stroke.miter_limit.max(SQRT_2);
        let bbox = path.control_box().inflate(extent, extent);
        if self.misses_target(props.transform.transform_rect_bbox(bbox)) {
            return;
        }

        let clip_path = self.set_paint(&props.paint, || path.bounding_box(), true);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }
        if let Some(outline) = single_segment_outline(path, self.ctx.stroke()) {
            self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
            self.ctx.fill_path(&outline);
        } else {
            self.ctx.stroke_path(path);
        }
        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    fn fill_path(&mut self, path: &BezPath, props: DrawProps<'a>, fill_rule: FillRule) {
        if !path.elements().is_empty()
            && self.misses_target(
                props
                    .transform
                    .transform_rect_bbox(path.control_box())
                    .inflate(2.0, 2.0),
            )
        {
            return;
        }
        self.ctx.set_fill_rule(convert_fill_rule(fill_rule));
        self.apply_draw_props(&props);

        let clip_path = self.set_paint(&props.paint, || path.bounding_box(), false);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, fill_rule);
        }

        self.ctx.fill_path(path);

        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    fn draw_path_impl(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        match draw_mode {
            DrawMode::Fill(f) => self.fill_path(path, props, *f),
            DrawMode::Stroke(s) => self.stroke_path(path, props, s, false),
            DrawMode::FillAndStroke(f, s) => {
                self.fill_path(path, props.clone(), *f);
                self.stroke_path(path, props, s, false);
            }
            DrawMode::Invisible => {}
        }
    }

    fn draw_rect_impl(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        match draw_mode {
            DrawMode::Fill(fill_rule) => {
                if self.misses_target(props.transform.transform_rect_bbox(*rect).inflate(2.0, 2.0))
                {
                    return;
                }
                self.ctx.set_fill_rule(convert_fill_rule(*fill_rule));
                self.apply_draw_props(&props);

                let clip_path = self.set_paint(&props.paint, || *rect, false);
                if let Some(clip_path) = clip_path.as_ref() {
                    self.push_clip_path_inner(clip_path, *fill_rule);
                }

                self.ctx.fill_rect(rect);

                if clip_path.is_some() {
                    self.ctx.pop_clip();
                }
            }
            DrawMode::Stroke(s) => {
                let path = rect.to_path(0.1);
                self.stroke_path(&path, props, s, false);
            }
            DrawMode::FillAndStroke(fill_rule, stroke_props) => {
                self.draw_rect_impl(rect, props.clone(), &DrawMode::Fill(*fill_rule));
                let path = rect.to_path(0.1);
                self.stroke_path(&path, props, stroke_props, false);
            }
            DrawMode::Invisible => {}
        }
    }

    // -------------------------------------------------------------------------
    // Glyphs & glyph cache
    // -------------------------------------------------------------------------

    fn hint(&self, glyph_run: &GlyphRun<'_, '_>) -> bool {
        self.settings.hinting && glyph_run.writing_mode() == WritingMode::Horizontal
    }

    fn cached_path(
        &self,
        id: u128,
        ppem: f32,
        build: impl FnOnce() -> Option<BezPath>,
    ) -> CachedOutlineEntry {
        let key = (id, ppem.to_bits());
        if let Some(entry) = self.cache.outline_cache.borrow().get(&key) {
            return entry.clone();
        }
        let entry = build().map(|path| {
            let bbox = path.control_box();
            (Rc::new(path), bbox)
        });
        self.cache
            .outline_cache
            .borrow_mut()
            .insert(key, entry.clone());
        entry
    }

    fn cached_hinted_outline(
        &self,
        glyph: &OutlineGlyph,
        id: u128,
        ppem: f32,
    ) -> CachedOutlineEntry {
        self.cached_path(id, ppem, || {
            glyph.hinted_outline(ppem, &self.cache.hinting_cache)
        })
    }

    fn cached_outline(&self, glyph: &OutlineGlyph, id: u128) -> (Rc<BezPath>, Rect) {
        self.cached_path(id, 0.0, || Some(glyph.outline()))
            .unwrap_or_else(|| (Rc::new(BezPath::new()), Rect::ZERO))
    }

    fn fill_outline(
        &self,
        glyph: &OutlineGlyph,
        id: u128,
        transform: Affine,
        hint: bool,
    ) -> (Rc<BezPath>, Rect, Affine, bool) {
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let ppem = d.abs() * 1000.0;

        if hint && b == 0.0 && (MIN_HINTING_PPEM..=MAX_HINTING_PPEM).contains(&ppem) {
            let ppem = ppem as f32;
            if let Some((hinted, cbox)) = self.cached_hinted_outline(glyph, id, ppem) {
                return (hinted, cbox, Affine::new([a, b, c, d, e, f.round()]), true);
            }
        }

        let (outline, cbox) = self.cached_outline(glyph, id);
        (outline, cbox, transform, false)
    }

    fn fill_cached_glyph(
        &mut self,
        glyph: u128,
        hinted: bool,
        outline: &BezPath,
        transform: Affine,
        color: AlphaColor<Srgb>,
    ) -> bool {
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let steps = (e * SUBPIXEL_STEPS).round() as i64;
        let x = steps.div_euclid(SUBPIXEL_STEPS as i64) as i32;
        let subpixel = steps.rem_euclid(SUBPIXEL_STEPS as i64) as u8;
        let y = f.round() as i32;
        let key = GlyphKey {
            glyph,
            hinted,
            linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
            subpixel,
        };

        let cached = {
            let mut cache = self.cache.glyph_cache.borrow_mut();
            if let Some(entry) = cache.entries.get(&key) {
                entry.clone()
            } else {
                let offset = f64::from(subpixel) / SUBPIXEL_STEPS;
                let Some(rasterized) =
                    cache.rasterize(outline, Affine::new([a, b, c, d, offset, 0.0]))
                else {
                    return false;
                };
                let rasterized = rasterized.map(Arc::new);
                let added_bytes = rasterized.as_ref().map_or(0, |g| {
                    usize::from(g.pixmap.width()) * usize::from(g.pixmap.height()) * 4
                });
                if cache.bytes.saturating_add(added_bytes) > MAX_GLYPH_CACHE_BYTES {
                    cache.entries.clear();
                    cache.bytes = 0;
                }
                cache.bytes += added_bytes;
                cache.entries.insert(key, rasterized.clone());
                rasterized
            }
        };

        let Some(cached) = cached else {
            return true;
        };

        let (width, height) = (cached.pixmap.width(), cached.pixmap.height());
        let gx = f64::from(x) + f64::from(cached.x);
        let gy = f64::from(y) + f64::from(cached.y);
        let glyph_rect = Rect::new(gx, gy, gx + f64::from(width), gy + f64::from(height));
        if self.misses_target(glyph_rect) {
            return true;
        }

        self.ctx.set_transform(Affine::translate((gx, gy)));
        self.ctx.set_paint_transform(Affine::IDENTITY);
        self.ctx.set_paint(Image {
            image: ImageSource::Pixmap(cached.pixmap.clone()),
            sampler: ImageSampler {
                x_extend: peniko::Extend::Pad,
                y_extend: peniko::Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        });
        let tint = color != BLACK;
        if tint {
            self.ctx.set_tint(Some(Tint {
                color,
                mode: TintMode::AlphaMask,
            }));
        }
        self.ctx
            .fill_rect(&Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
        if tint {
            self.ctx.set_tint(None);
        }

        true
    }

    fn fill_glyph(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        hint: bool,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let id = glyph.identifier().glyph_key();
                let (outline, _, transform, _) =
                    self.fill_outline(glyph, id, props.transform * transform, hint);
                let props = DrawProps { transform, ..props };
                self.fill_path(outline.as_ref(), props, FillRule::NonZero);
            }
            Glyph::Type3(glyph) => {
                self.in_type3_glyph = true;
                glyph.interpret(self, props.transform, transform, &props.paint);
                self.in_type3_glyph = false;
            }
        }
    }

    fn stroke_glyph(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        stroke_props: &StrokeProps,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let (outline, _) = self.cached_outline(glyph, glyph.identifier().glyph_key());
                self.stroke_path(
                    &(transform * outline.as_ref().clone()),
                    props,
                    stroke_props,
                    true,
                );
            }
            Glyph::Type3(glyph) => {
                glyph.interpret(self, props.transform, transform, &props.paint);
            }
        }
    }

    fn transformed_fill_outlines(
        &self,
        glyph_run: &GlyphRun<'_, '_>,
        transform: Affine,
    ) -> Vec<BezPath> {
        let inverse = transform.inverse();
        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };
                let (path, _, glyph_transform, _) = self.fill_outline(
                    outline,
                    outline.identifier().glyph_key(),
                    transform * glyph.transform(),
                    self.hint(glyph_run),
                );
                Some(inverse * glyph_transform * path.as_ref().clone())
            })
            .collect()
    }

    fn transformed_outlines(&self, glyph_run: &GlyphRun<'_, '_>) -> Vec<BezPath> {
        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };
                let (outline, _) = self.cached_outline(outline, outline.identifier().glyph_key());
                Some(glyph.transform() * outline.as_ref().clone())
            })
            .collect()
    }

    fn outline_bbox(outlines: &[BezPath]) -> Rect {
        outlines
            .iter()
            .filter(|outline| !outline.elements().is_empty())
            .map(Shape::bounding_box)
            .reduce(|bbox, glyph_bbox| bbox.union(glyph_bbox))
            .unwrap_or(Rect::ZERO)
    }

    fn begin_fill_run(&mut self, props: &DrawProps<'a>, bbox: Rect) -> Option<BezPath> {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.apply_draw_props(props);
        let clip_path = self.set_paint(&props.paint, || bbox, false);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }
        clip_path
    }

    fn begin_stroke_run(
        &mut self,
        props: &DrawProps<'a>,
        stroke_props: &StrokeProps,
        bbox: Rect,
    ) -> Option<BezPath> {
        self.apply_draw_props(props);
        self.set_stroke_properties(stroke_props, true);
        let clip_path = self.set_paint(&props.paint, || bbox, true);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }
        clip_path
    }

    fn finish_run(&mut self, clip_path: Option<BezPath>) {
        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    fn fill_outline_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: &DrawProps<'a>) {
        match &props.paint {
            Paint::Color(color) => {
                let color = color.to_rgba().to_rgba8();
                let color = AlphaColor::from_rgba8(color[0], color[1], color[2], color[3]);
                let hint = self.hint(glyph_run);
                let use_cache = self.settings.glyph_caching
                    && self.settings.aliasing_threshold.is_none()
                    && glyph_run.writing_mode() == WritingMode::Horizontal;
                let clip_path = self.begin_fill_run(props, Rect::ZERO);
                for glyph in glyph_run.glyphs() {
                    let Glyph::Outline(outline) = &**glyph else {
                        continue;
                    };
                    let id = outline.identifier().glyph_key();
                    let (path, cbox, transform, hinted) =
                        self.fill_outline(outline, id, props.transform * glyph.transform(), hint);
                    if path.elements().is_empty()
                        || self.misses_target(transform.transform_rect_bbox(cbox).inflate(2.0, 2.0))
                    {
                        continue;
                    }
                    if !use_cache || !self.fill_cached_glyph(id, hinted, &path, transform, color) {
                        self.ctx.set_paint(color);
                        self.ctx.set_transform(transform);
                        self.ctx.fill_path(path.as_ref());
                    }
                }
                self.finish_run(clip_path);
            }
            Paint::Pattern(_) => {
                let outlines = self.transformed_fill_outlines(glyph_run, props.transform);
                let clip_path = self.begin_fill_run(props, Self::outline_bbox(&outlines));
                for outline in &outlines {
                    self.ctx.fill_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    fn stroke_outline_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: &DrawProps<'a>,
        stroke_props: &StrokeProps,
    ) {
        match &props.paint {
            Paint::Color(_) => {
                let clip_path = self.begin_stroke_run(props, stroke_props, Rect::ZERO);
                for glyph in glyph_run.glyphs() {
                    let Glyph::Outline(outline) = &**glyph else {
                        continue;
                    };
                    let (outline, _) =
                        self.cached_outline(outline, outline.identifier().glyph_key());
                    let outline = glyph.transform() * outline.as_ref().clone();
                    self.ctx.stroke_path(&outline);
                }
                self.finish_run(clip_path);
            }
            Paint::Pattern(_) => {
                let outlines = self.transformed_outlines(glyph_run);
                let clip_path =
                    self.begin_stroke_run(props, stroke_props, Self::outline_bbox(&outlines));
                for outline in &outlines {
                    self.ctx.stroke_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    fn draw_glyph_run_impl(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let outlines_only = glyph_run
            .glyphs()
            .iter()
            .all(|glyph| matches!(&**glyph, Glyph::Outline(_)));

        if !outlines_only {
            let hint = self.hint(glyph_run);
            for glyph in glyph_run.glyphs() {
                let transform = glyph.transform();
                match draw_mode {
                    DrawMode::Fill(_) => self.fill_glyph(glyph, props.clone(), transform, hint),
                    DrawMode::Stroke(stroke) => {
                        self.stroke_glyph(glyph, props.clone(), transform, stroke);
                    }
                    DrawMode::FillAndStroke(_, stroke) => {
                        self.fill_glyph(glyph, props.clone(), transform, hint);
                        self.stroke_glyph(glyph, props.clone(), transform, stroke);
                    }
                    DrawMode::Invisible => {}
                }
            }
            return;
        }

        match draw_mode {
            DrawMode::Fill(_) => self.fill_outline_run(glyph_run, &props),
            DrawMode::Stroke(stroke) => self.stroke_outline_run(glyph_run, &props, stroke),
            DrawMode::FillAndStroke(_, stroke) => {
                self.fill_outline_run(glyph_run, &props);
                self.stroke_outline_run(glyph_run, &props, stroke);
            }
            DrawMode::Invisible => {}
        }
    }

    // -------------------------------------------------------------------------
    // Tile-ROI image drawing & caching
    // -------------------------------------------------------------------------

    fn draw_pixmap(&mut self, pixmap: Arc<Pixmap>, quality: ImageQuality, transform: Affine) {
        let (width, height) = (pixmap.width(), pixmap.height());
        let image = Image {
            image: ImageSource::Pixmap(pixmap),
            sampler: ImageSampler {
                x_extend: peniko::Extend::Pad,
                y_extend: peniko::Extend::Pad,
                quality,
                alpha: 1.0,
            },
        };

        self.ctx.set_transform(transform);
        self.ctx.set_paint(image);
        self.ctx
            .fill_rect(&Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
    }

    fn compute_roi(&self, image_to_tile: Affine, src_w: u32, src_h: u32) -> Option<ImageRoiPlan> {
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let det = image_to_tile.determinant();
        if !det.is_finite() || det.abs() < 1e-18 {
            return None;
        }

        let (x_adv, y_adv) = x_y_advances(&image_to_tile);
        let x_scale = x_adv.length() as f32;
        let y_scale = y_adv.length() as f32;
        let needs_resize = x_scale < 1.0 || y_scale < 1.0;

        let max_down = f32::from(u16::MAX / 2);
        let full_dst_w = if x_scale < 1.0 {
            (src_w as f32 * x_scale).ceil().max(1.0).min(max_down) as u32
        } else {
            src_w
        };
        let full_dst_h = if y_scale < 1.0 {
            (src_h as f32 * y_scale).ceil().max(1.0).min(max_down) as u32
        } else {
            src_h
        };

        let down_to_src = if full_dst_w != src_w || full_dst_h != src_h {
            Affine::scale_non_uniform(
                f64::from(src_w) / f64::from(full_dst_w),
                f64::from(src_h) / f64::from(full_dst_h),
            )
        } else {
            Affine::IDENTITY
        };
        let down_to_tile = image_to_tile * down_to_src;

        // Type 3 glyph images are tiny and require a 2px transparent border around the entire image.
        if self.in_type3_glyph
            && full_dst_w <= u32::from(u16::MAX) - 4
            && full_dst_h <= u32::from(u16::MAX) - 4
        {
            return Some(ImageRoiPlan {
                full_dst_w,
                full_dst_h,
                dx0: 0,
                dy0: 0,
                dx1: full_dst_w,
                dy1: full_dst_h,
                roi_transform: down_to_tile,
                needs_resize,
            });
        }

        let tile_rect = self.target_rect();
        let down_bbox = down_to_tile.inverse().transform_rect_bbox(tile_rect);
        if down_bbox.x1 <= 0.0
            || down_bbox.y1 <= 0.0
            || down_bbox.x0 >= f64::from(full_dst_w)
            || down_bbox.y0 >= f64::from(full_dst_h)
        {
            return None;
        }

        // Pad by 2 pixels in downscaled space so bilinear/bicubic sampling never hits the crop edge.
        let mut dx0 = (down_bbox.x0.floor() - 2.0).max(0.0) as u32;
        let mut dy0 = (down_bbox.y0.floor() - 2.0).max(0.0) as u32;
        let mut dx1 = (down_bbox.x1.ceil() + 2.0).min(f64::from(full_dst_w)) as u32;
        let mut dy1 = (down_bbox.y1.ceil() + 2.0).min(f64::from(full_dst_h)) as u32;

        // Ensure cropped ROI fits inside vello_cpu's u16 Pixmap dimensions.
        let max_u16 = u32::from(u16::MAX);
        if dx1.saturating_sub(dx0) > max_u16 {
            dx0 = down_bbox.x0.floor().max(0.0) as u32;
            dx1 = (down_bbox.x1.ceil().min(f64::from(full_dst_w)) as u32).min(dx0 + max_u16);
        }
        if dy1.saturating_sub(dy0) > max_u16 {
            dy0 = down_bbox.y0.floor().max(0.0) as u32;
            dy1 = (down_bbox.y1.ceil().min(f64::from(full_dst_h)) as u32).min(dy0 + max_u16);
        }
        if dx1 <= dx0 || dy1 <= dy0 {
            return None;
        }

        let roi_transform = down_to_tile * Affine::translate((f64::from(dx0), f64::from(dy0)));

        Some(ImageRoiPlan {
            full_dst_w,
            full_dst_h,
            dx0,
            dy0,
            dx1,
            dy1,
            roi_transform,
            needs_resize,
        })
    }

    fn finish_and_draw_rgba(
        &mut self,
        mut rgba: Vec<u8>,
        mut w: u32,
        mut h: u32,
        mut may_have_transparency: bool,
        interpolate: bool,
        needs_resize: bool,
        mut transform: Affine,
    ) {
        let mut quality = if interpolate || self.settings.force_image_interpolation {
            ImageQuality::Medium
        } else {
            ImageQuality::Low
        };
        if needs_resize && self.in_type3_glyph {
            quality = ImageQuality::High;
        }

        if self.in_type3_glyph {
            let row_stride = w as usize * 4;
            let padded_w = w + 4;
            let padded_h = h + 4;
            let mut padded = vec![0u8; padded_w as usize * padded_h as usize * 4];
            let padded_stride = padded_w as usize * 4;
            for (y, row) in rgba.chunks_exact(row_stride).enumerate() {
                let dst_off = (y + 2) * padded_stride + 8;
                padded[dst_off..dst_off + row_stride].copy_from_slice(row);
            }
            w = padded_w;
            h = padded_h;
            transform *= Affine::translate((-2.0, -2.0));
            may_have_transparency = true;
            rgba = padded;
        }

        let Ok(pw) = u16::try_from(w) else {
            return;
        };
        let Ok(ph) = u16::try_from(h) else {
            return;
        };

        let pixmap = Pixmap::from_parts(
            rgba,
            pw,
            ph,
            PixelMetadata {
                may_have_transparency,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
            },
        );
        self.draw_pixmap(Arc::new(pixmap), quality, transform);
    }

    fn draw_solid_alpha_roi(
        &mut self,
        color: [u8; 3],
        alpha: &[u8],
        alpha_w: u32,
        alpha_h: u32,
        alpha_interpolate: bool,
        image_to_tile: Affine,
    ) {
        let Some(plan) = self.compute_roi(image_to_tile, alpha_w, alpha_h) else {
            return;
        };
        let rgba = render_solid_alpha_roi_rgba(
            color,
            alpha,
            alpha_w,
            alpha_h,
            plan.full_dst_w,
            plan.full_dst_h,
            plan.dx0,
            plan.dy0,
            plan.dx1,
            plan.dy1,
        );
        self.finish_and_draw_rgba(
            rgba,
            plan.dx1 - plan.dx0,
            plan.dy1 - plan.dy0,
            true,
            alpha_interpolate,
            plan.needs_resize,
            plan.roi_transform,
        );
    }

    fn draw_cached_image(&mut self, cached: &CachedImageData, image_to_tile: Affine) {
        let img_w = cached.width();
        let img_h = cached.height();
        let interpolate = cached.interpolate() || self.settings.force_image_interpolation;

        // Check for mismatched alpha dimensions or interpolation (matches hayro::image::draw_image).
        let mismatched_alpha = match cached {
            CachedImageData::Packed1Bit { .. } => None,
            CachedImageData::Luma8 { alpha, .. } | CachedImageData::Rgb8 { alpha, .. } => {
                alpha.as_ref().filter(|a| {
                    a.width != img_w
                        || a.height != img_h
                        || (a.interpolate || self.settings.force_image_interpolation) != interpolate
                })
            }
        };

        if let Some(alpha) = mismatched_alpha {
            let mask_transform = image_to_tile
                * Affine::scale_non_uniform(
                    f64::from(img_w) / f64::from(alpha.width),
                    f64::from(img_h) / f64::from(alpha.height),
                );
            self.ctx.push_layer(None, None, None, None, None);
            self.ctx.set_transform(image_to_tile);
            self.draw_cached_color_only(cached, image_to_tile);

            self.ctx.push_layer(
                None,
                Some(peniko::BlendMode::new(Mix::Normal, Compose::DestIn)),
                None,
                None,
                None,
            );
            self.ctx.set_transform(mask_transform);
            self.draw_solid_alpha_roi(
                [0, 0, 0],
                &alpha.data,
                alpha.width,
                alpha.height,
                alpha.interpolate,
                mask_transform,
            );
            self.ctx.pop_layer();
            self.ctx.pop_layer();
            self.ctx.set_transform(image_to_tile);
            return;
        }

        let Some(plan) = self.compute_roi(image_to_tile, img_w, img_h) else {
            return;
        };
        let roi_w = plan.dx1 - plan.dx0;
        let roi_h = plan.dy1 - plan.dy0;

        let (rgba, may_have_transparency) = match cached {
            CachedImageData::Packed1Bit {
                data,
                width,
                height,
                row_bytes,
                lut2,
                ..
            } => (
                render_packed_1bit_roi_opaque_rgba(
                    data,
                    *width,
                    *height,
                    *row_bytes,
                    *lut2,
                    plan.full_dst_w,
                    plan.full_dst_h,
                    plan.dx0,
                    plan.dy0,
                    plan.dx1,
                    plan.dy1,
                ),
                false,
            ),
            CachedImageData::Luma8 {
                data,
                width,
                height,
                alpha,
                ..
            } => (
                render_luma8_roi_rgba(
                    data,
                    alpha.as_ref().map(|a| a.data.as_slice()),
                    *width,
                    *height,
                    plan.full_dst_w,
                    plan.full_dst_h,
                    plan.dx0,
                    plan.dy0,
                    plan.dx1,
                    plan.dy1,
                ),
                alpha.is_some(),
            ),
            CachedImageData::Rgb8 {
                data,
                width,
                height,
                alpha,
                ..
            } => (
                render_rgb8_roi_rgba(
                    data,
                    alpha.as_ref().map(|a| a.data.as_slice()),
                    *width,
                    *height,
                    plan.full_dst_w,
                    plan.full_dst_h,
                    plan.dx0,
                    plan.dy0,
                    plan.dx1,
                    plan.dy1,
                ),
                alpha.is_some(),
            ),
        };

        self.finish_and_draw_rgba(
            rgba,
            roi_w,
            roi_h,
            may_have_transparency,
            cached.interpolate(),
            plan.needs_resize,
            plan.roi_transform,
        );
    }

    fn draw_cached_color_only(&mut self, cached: &CachedImageData, image_to_tile: Affine) {
        let img_w = cached.width();
        let img_h = cached.height();
        let Some(plan) = self.compute_roi(image_to_tile, img_w, img_h) else {
            return;
        };
        let roi_w = plan.dx1 - plan.dx0;
        let roi_h = plan.dy1 - plan.dy0;

        let rgba = match cached {
            CachedImageData::Packed1Bit {
                data,
                width,
                height,
                row_bytes,
                lut2,
                ..
            } => render_packed_1bit_roi_opaque_rgba(
                data,
                *width,
                *height,
                *row_bytes,
                *lut2,
                plan.full_dst_w,
                plan.full_dst_h,
                plan.dx0,
                plan.dy0,
                plan.dx1,
                plan.dy1,
            ),
            CachedImageData::Luma8 {
                data,
                width,
                height,
                ..
            } => render_luma8_roi_rgba(
                data,
                None,
                *width,
                *height,
                plan.full_dst_w,
                plan.full_dst_h,
                plan.dx0,
                plan.dy0,
                plan.dx1,
                plan.dy1,
            ),
            CachedImageData::Rgb8 {
                data,
                width,
                height,
                ..
            } => render_rgb8_roi_rgba(
                data,
                None,
                *width,
                *height,
                plan.full_dst_w,
                plan.full_dst_h,
                plan.dx0,
                plan.dy0,
                plan.dx1,
                plan.dy1,
            ),
        };

        self.finish_and_draw_rgba(
            rgba,
            roi_w,
            roi_h,
            false,
            cached.interpolate(),
            plan.needs_resize,
            plan.roi_transform,
        );
    }

    fn draw_stencil_luma(&mut self, stencil: LumaData, paint: &Paint<'a>, mut transform: Affine) {
        transform *= Affine::scale_non_uniform(
            f64::from(stencil.scale_factors.0),
            f64::from(stencil.scale_factors.1),
        );
        match paint {
            Paint::Color(c) => {
                let color = c.to_rgba().to_rgba8();
                let alpha = color[3];

                let blend_mode = self.ctx.blend_mode();
                let push_layer = alpha != 255 || blend_mode != peniko::BlendMode::default();
                self.ctx.set_transform(transform);
                if push_layer {
                    self.ctx.push_layer(
                        None,
                        Some(blend_mode),
                        Some(f32::from(alpha) / 255.0),
                        None,
                        None,
                    );
                }
                let old_rule = *self.ctx.fill_rule();
                self.ctx.set_fill_rule(Fill::NonZero);

                self.draw_solid_alpha_roi(
                    [color[0], color[1], color[2]],
                    &stencil.data,
                    stencil.width,
                    stencil.height,
                    stencil.interpolate,
                    transform,
                );

                if push_layer {
                    self.ctx.pop_layer();
                }
                self.ctx.set_fill_rule(old_rule);
            }
            Paint::Pattern(_) => {
                let (width, height) = (self.ctx.width(), self.ctx.height());
                let stencil_rect = Rect::new(
                    0.0,
                    0.0,
                    f64::from(stencil.width),
                    f64::from(stencil.height),
                );
                let mask_pix = {
                    let mut ctx = self.child_context(width, height);
                    let mut sub_renderer =
                        TileRenderer::new(&mut ctx, self.cache, self.settings, true);
                    let mut sub_pix = Pixmap::new(width, height);
                    sub_renderer.ctx.set_transform(transform);
                    sub_renderer.draw_solid_alpha_roi(
                        [255, 255, 255],
                        &stencil.data,
                        stencil.width,
                        stencil.height,
                        stencil.interpolate,
                        transform,
                    );
                    sub_renderer.ctx.flush();
                    let mut resources = Resources::default();
                    sub_renderer.ctx.render(&mut sub_pix, &mut resources);
                    sub_pix
                };

                self.ctx.push_layer(
                    None,
                    Some(self.ctx.blend_mode()),
                    None,
                    Some(Mask::new_luminance(&mask_pix)),
                    None,
                );
                self.ctx.set_transform(transform);

                let clip_path = self.set_paint(paint, || stencil_rect, false);
                if let Some(clip_path) = clip_path.as_ref() {
                    self.push_clip_path_inner(clip_path, FillRule::NonZero);
                }
                self.ctx.fill_rect(&stencil_rect);
                if clip_path.is_some() {
                    self.ctx.pop_clip();
                }
                self.ctx.pop_layer();
            }
        }
    }

    fn draw_pdf_image(
        &mut self,
        image: hayro::hayro_interpret::Image<'a, '_>,
        props: ImageDrawProps<'a>,
    ) {
        let ordinal = if self.is_nested {
            None
        } else {
            let cur = self.draw_ordinal;
            self.draw_ordinal = self.draw_ordinal.wrapping_add(1);
            Some(cur)
        };

        let local = Rect::new(
            0.0,
            0.0,
            f64::from(image.width()),
            f64::from(image.height()),
        );
        if self.misses_target(props.transform.transform_rect_bbox(local)) {
            return;
        }

        self.apply_image_props(&props);
        let mut transform = props.transform;
        self.ctx.set_paint_transform(Affine::IDENTITY);
        self.ctx.set_aliasing_threshold(Some(1));

        let (x, y) = x_y_advances(&transform);
        let target_width = (x.length() * f64::from(image.width())).ceil() as u32;
        let target_height = (y.length() * f64::from(image.height())).ceil() as u32;

        match image {
            hayro::hayro_interpret::Image::Stencil(s) => {
                // `StencilImage` only exposes its `Paint` inside `with_stencil`;
                // ROI cropping still bounds temporary RGBA allocations to the tile.
                s.with_stencil(
                    |stencil, paint| {
                        self.draw_stencil_luma(stencil, paint, transform);
                    },
                    Some((target_width, target_height)),
                );
            }
            hayro::hayro_interpret::Image::Raster(r) => {
                let cached = self.cache.image_cache.borrow_mut().get_or_decode_raster(
                    &r,
                    Some((target_width, target_height)),
                    &self.cache.page_meta,
                    ordinal,
                );
                if let Some(cached) = cached {
                    let (sx, sy) = cached.scale_factors();
                    transform *= Affine::scale_non_uniform(f64::from(sx), f64::from(sy));
                    self.ctx.set_transform(transform);
                    self.draw_cached_image(&cached, transform);
                }
            }
        }

        self.ctx
            .set_aliasing_threshold(self.settings.aliasing_threshold);
    }
}

impl<'a> Device<'a> for TileRenderer<'_, 'a> {
    fn draw_image(
        &mut self,
        image: hayro::hayro_interpret::Image<'a, '_>,
        props: ImageDrawProps<'a>,
    ) {
        self.draw_pdf_image(image, props);
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        self.push_clip_path_impl(clip_path);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        self.push_clip_rect_impl(rect);
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        _: bool,
        _: bool,
    ) {
        self.push_transparency_group_impl(opacity, mask, blend_mode);
    }

    fn pop_clip(&mut self) {
        self.pop_clip_impl();
    }

    fn pop_transparency_group(&mut self) {
        self.pop_transparency_group_impl();
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.draw_path_impl(path, props, draw_mode);
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.draw_rect_impl(rect, props, draw_mode);
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        self.draw_glyph_run_impl(glyph_run, props, draw_mode);
    }
}

struct ImageRoiPlan {
    full_dst_w: u32,
    full_dst_h: u32,
    dx0: u32,
    dy0: u32,
    dx1: u32,
    dy1: u32,
    roi_transform: Affine,
    needs_resize: bool,
}

fn sample_shading_texture(
    encoded: &hayro::hayro_interpret::encode::EncodedShadingPattern,
    bbox: Rect,
) -> (Image, Affine) {
    let bbox = bbox.expand();
    let (width, height) = texture_dimensions(bbox, 1.0);
    let mut image = Vec::with_capacity(width as usize * height as usize * 4);
    let mut may_have_transparency = false;
    let (width, height, transform) = encoded.sample_texture(bbox, 1.0, |sample| {
        let pixel = AlphaColor::<Srgb>::new(sample).premultiply().to_rgba8();
        may_have_transparency |= pixel.a != 255;
        image.extend_from_slice(&[pixel.r, pixel.g, pixel.b, pixel.a]);
    });

    let pixmap = Pixmap::from_parts(
        image,
        width as u16,
        height as u16,
        PixelMetadata {
            may_have_transparency,
            ..Default::default()
        },
    );

    let img = Image {
        image: ImageSource::Pixmap(Arc::new(pixmap)),
        sampler: ImageSampler {
            x_extend: peniko::Extend::Pad,
            y_extend: peniko::Extend::Pad,
            quality: ImageQuality::Medium,
            alpha: 1.0,
        },
    };
    (img, transform)
}

fn draw_soft_mask<'a>(
    mask: &SoftMask<'a>,
    settings: VelloRenderSettings,
    width: u16,
    height: u16,
    cache: &TileRenderCache<'a>,
    render_settings: TileRenderSettings,
) -> Mask {
    let mut ctx = RenderContext::new_with(width, height, derive_settings(&settings));
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);
    let mut renderer = TileRenderer::new(&mut ctx, cache, render_settings, true);

    let bg_color = mask.background_color().to_rgba();
    let apply_bg = bg_color.to_rgba8() != BLACK.to_rgba8().to_u8_array();

    if apply_bg {
        renderer
            .ctx
            .set_paint(AlphaColor::<Srgb>::new(bg_color.components()));
        renderer
            .ctx
            .fill_rect(&Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
        renderer.ctx.push_layer(None, None, None, None, None);
    }

    mask.interpret(&mut renderer);

    if apply_bg {
        renderer.ctx.pop_layer();
    }

    let mut pix = Pixmap::new(width, height);
    renderer.ctx.flush();
    let mut resources = Resources::default();
    renderer.ctx.render(&mut pix, &mut resources);

    let mut rendered_mask = match mask.mask_type() {
        MaskType::Luminosity => Mask::new_luminance(&pix),
        MaskType::Alpha => Mask::new_alpha(&pix),
    };

    if let Some(transfer_function) = mask.transfer_function() {
        let mut map = Vec::with_capacity(
            usize::from(rendered_mask.width()) * usize::from(rendered_mask.height()),
        );
        for y in 0..rendered_mask.height() {
            for x in 0..rendered_mask.width() {
                map.push(rendered_mask.sample(x, y));
            }
        }
        transfer_function.apply_to(&mut map);
        rendered_mask = Mask::from_parts(map, rendered_mask.width(), rendered_mask.height());
    }

    rendered_mask
}

fn derive_settings(settings: &VelloRenderSettings) -> VelloRenderSettings {
    VelloRenderSettings {
        num_threads: 0,
        ..*settings
    }
}

fn convert_fill_rule(fill_rule: FillRule) -> Fill {
    match fill_rule {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn convert_blend_mode(blend_mode: BlendMode) -> peniko::BlendMode {
    let mix = match blend_mode {
        BlendMode::Normal => Mix::Normal,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Screen => Mix::Screen,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::SoftLight => Mix::SoftLight,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Color => Mix::Color,
        BlendMode::Luminosity => Mix::Luminosity,
    };

    peniko::BlendMode::new(mix, Compose::SrcOver)
}

fn max_factor(transform: &Affine) -> f32 {
    let c = transform.as_coeffs();
    let scale_skew = Affine::new([c[0], c[1], c[2], c[3], 0.0, 0.0]);
    let x_advance = scale_skew * Point::new(1.0, 0.0);
    let y_advance = scale_skew * Point::new(0.0, 1.0);
    x_advance
        .to_vec2()
        .length()
        .max(y_advance.to_vec2().length()) as f32
}

fn single_segment_outline(path: &BezPath, stroke: &kurbo::Stroke) -> Option<BezPath> {
    use kurbo::Cap;

    if !stroke.dash_pattern.is_empty() || stroke.start_cap != stroke.end_cap {
        return None;
    }

    let (p0, p1) = match path.elements() {
        [PathEl::MoveTo(p0), PathEl::LineTo(p1)] => (*p0, *p1),
        _ => return None,
    };

    let d = p1 - p0;
    let len = d.hypot();
    if len <= 0.0 || !len.is_finite() {
        return None;
    }

    let half = 0.5 * stroke.width;
    let dir = d / len;
    let n = kurbo::Vec2::new(-dir.y, dir.x) * half;
    let (a, b) = match stroke.start_cap {
        Cap::Butt => (p0, p1),
        Cap::Square => (p0 - dir * half, p1 + dir * half),
        Cap::Round => return None,
    };

    Some(BezPath::from_vec(vec![
        PathEl::MoveTo(a + n),
        PathEl::LineTo(b + n),
        PathEl::LineTo(b - n),
        PathEl::LineTo(a - n),
        PathEl::ClosePath,
    ]))
}

struct TileAxis {
    start: f64,
    scale: f64,
    size: u16,
    step: f64,
    copies: RangeInclusive<i32>,
    extend: peniko::Extend,
}

impl TileAxis {
    fn new(scale: f64, cell: Range<f64>, step: f32, area: Range<f64>) -> Self {
        let step = f64::from(step.abs());
        let width = cell.end - cell.start;
        let visible = (area.end - area.start).max(0.0);
        let repeat = visible >= step;

        let scale = (step * scale).round().max(1.0) / step;

        if repeat {
            Self {
                start: cell.start,
                scale,
                size: (step * scale).round() as u16,
                step,
                copies: (-width / step).floor() as i32 + 1..=0,
                extend: peniko::Extend::Repeat,
            }
        } else {
            let start = cell.start + ((area.start - cell.start) * scale).floor() / scale;
            Self {
                start,
                scale,
                size: ((area.end - start) * scale).ceil().max(1.0) as u16,
                step,
                copies: ((area.start - cell.end) / step).ceil() as i32
                    ..=((area.end - cell.start) / step).floor() as i32,
                extend: peniko::Extend::Pad,
            }
        }
    }
}
