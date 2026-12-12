use super::image_cache::{DecodedRaster, DrawnImage, DrawnKey};
use super::Renderer;
use fearless_simd::{mask8x32, u16x16, u8x32, Level, Select, Simd, SimdBase, SimdInto};
use hayro_interpret::util::x_y_advances;
use hayro_interpret::{FillRule, ImageData, ImageDrawProps, LumaData, Paint, RgbData};
use kurbo::{Affine, Rect};
use pic_scale::{
    ImageSize, ImageStore, ImageStoreMut, PicScaleError, Resampling, ResamplingFunction, Scaler,
};
use std::rc::Rc;
use std::sync::Arc;
use vello_cpu::peniko::{Compose, Fill, ImageQuality, ImageSampler, Mix};
use vello_cpu::{peniko, Image, ImageSource, Mask, PixelMetadata, Pixmap};

// Hermite has no negative weights, so resampled premultiplied color never exceeds alpha.
pub(super) const RESAMPLING_FUNCTION: ResamplingFunction = ResamplingFunction::Hermite;

#[derive(Clone, Copy)]
enum ImagePixelFormat {
    Luma,
    Rgb,
    PremultipliedRgba,
}

struct SolidColorImage {
    color: [u8; 3],
    width: u32,
    height: u32,
    interpolate: bool,
}

// EVB: image data is borrowed, so a decoded image cached by the slice is drawn
// without copying it.
enum RenderImageData<'d> {
    Rgb(&'d RgbData),
    Luma(&'d LumaData),
    Solid(SolidColorImage),
}

impl<'d> From<&'d ImageData> for RenderImageData<'d> {
    fn from(value: &'d ImageData) -> Self {
        match value {
            ImageData::Rgb(rgb) => Self::Rgb(rgb),
            ImageData::Luma(luma) => Self::Luma(luma),
        }
    }
}

impl RenderImageData<'_> {
    fn width(&self) -> u32 {
        match self {
            Self::Rgb(d) => d.width,
            Self::Luma(d) => d.width,
            Self::Solid(d) => d.width,
        }
    }

    fn height(&self) -> u32 {
        match self {
            Self::Rgb(d) => d.height,
            Self::Luma(d) => d.height,
            Self::Solid(d) => d.height,
        }
    }

    fn interpolate(&self) -> bool {
        match self {
            Self::Rgb(d) => d.interpolate,
            Self::Luma(d) => d.interpolate,
            Self::Solid(d) => d.interpolate,
        }
    }
}

/// EVB: image pixels at their drawn size, before expansion to premultiplied RGBA8.
/// Upstream builds the RGBA8 buffer for the whole image right away; here the
/// expansion waits until the region the target shows is known.
enum ImagePlanes<'p> {
    Luma(&'p [u8]),
    Rgb(&'p [u8]),
    /// Straight alpha, premultiplied on expansion.
    LumaAlpha(&'p [u8], &'p [u8]),
    /// Straight alpha, premultiplied on expansion.
    RgbAlpha(&'p [u8], &'p [u8]),
    /// One color under straight alpha, premultiplied on expansion.
    SolidAlpha([u8; 3], &'p [u8]),
    PremultipliedRgba(&'p [u8]),
}

/// EVB: upstream's size and quality decisions for one image draw.
struct ImagePlan {
    cur_transform: Affine,
    additional_transform: Affine,
    quality: ImageQuality,
    may_have_transparency: bool,
    needs_resize: bool,
    source_size: (u32, u32),
    size: (u32, u32),
    padded: bool,
    whole: bool,
}

/// EVB: the owned planes of a resampled image.
enum Planes {
    Luma(Vec<u8>),
    Rgb(Vec<u8>),
    SolidAlpha([u8; 3], Vec<u8>),
    PremultipliedRgba(Vec<u8>),
}

impl<'p> From<&'p Planes> for ImagePlanes<'p> {
    fn from(planes: &'p Planes) -> Self {
        match planes {
            Planes::Luma(data) => Self::Luma(data),
            Planes::Rgb(data) => Self::Rgb(data),
            Planes::SolidAlpha(color, alpha) => Self::SolidAlpha(*color, alpha),
            Planes::PremultipliedRgba(data) => Self::PremultipliedRgba(data),
        }
    }
}

impl ImagePlanes<'_> {
    /// Premultiplied RGBA8 for the pixel columns `x0..x1` of rows `y0..y1`.
    /// Each pixel gets exactly the value upstream computes for the whole image.
    fn expand(&self, level: Level, width: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> Vec<u8> {
        let width = width as usize;
        let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
        let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
        fn row(
            data: &[u8],
            width: usize,
            x0: usize,
            x1: usize,
            y: usize,
            channels: usize,
        ) -> &[u8] {
            &data[(y * width + x0) * channels..(y * width + x1) * channels]
        }
        let mut premultiply = false;
        for y in y0..y1 {
            match self {
                Self::Luma(luma) => {
                    out.extend(
                        row(luma, width, x0, x1, y, 1)
                            .iter()
                            .flat_map(|g| [*g, *g, *g, 255]),
                    );
                }
                Self::Rgb(rgb) => out.extend(
                    row(rgb, width, x0, x1, y, 3)
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255]),
                ),
                Self::LumaAlpha(luma, alpha) => {
                    premultiply = true;
                    out.extend(
                        row(luma, width, x0, x1, y, 1)
                            .iter()
                            .zip(row(alpha, width, x0, x1, y, 1))
                            .flat_map(|(g, a)| [*g, *g, *g, *a]),
                    );
                }
                Self::RgbAlpha(rgb, alpha) => {
                    premultiply = true;
                    out.extend(
                        row(rgb, width, x0, x1, y, 3)
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .zip(row(alpha, width, x0, x1, y, 1))
                            .flat_map(|(rgb, a)| [rgb[0], rgb[1], rgb[2], *a]),
                    );
                }
                Self::SolidAlpha([r, g, b], alpha) => {
                    premultiply = true;
                    out.extend(
                        row(alpha, width, x0, x1, y, 1)
                            .iter()
                            .flat_map(|a| [*r, *g, *b, *a]),
                    );
                }
                Self::PremultipliedRgba(rgba) => {
                    out.extend_from_slice(row(rgba, width, x0, x1, y, 4))
                }
            }
        }
        if premultiply {
            premultiply_rgba(level, &mut out);
        }
        out
    }
}

impl Renderer<'_> {
    fn draw_image_with_alpha_mask(
        &mut self,
        image_data: RenderImageData<'_>,
        alpha_data: &LumaData,
    ) {
        let img_width = image_data.width();
        let img_height = image_data.height();
        let image_transform = *self.ctx.transform();
        let mask_transform = image_transform
            * Affine::scale_non_uniform(
                img_width as f64 / alpha_data.width as f64,
                img_height as f64 / alpha_data.height as f64,
            );
        let mask_image = SolidColorImage {
            color: [0; 3],
            width: alpha_data.width,
            height: alpha_data.height,
            interpolate: alpha_data.interpolate,
        };

        self.ctx.push_layer(None, None, None, None, None);
        self.ctx.set_transform(image_transform);
        self.draw_image(image_data, None);

        self.ctx.push_layer(
            None,
            Some(peniko::BlendMode::new(Mix::Normal, Compose::DestIn)),
            None,
            None,
            None,
        );
        self.ctx.set_transform(mask_transform);
        // No recursion: the solid image's size and interpolation always match `alpha_data`.
        self.draw_image(RenderImageData::Solid(mask_image), Some(alpha_data));
        self.ctx.pop_layer();
        self.ctx.pop_layer();
        self.ctx.set_transform(image_transform);
    }

    // EVB: upstream's `draw_image`, split into planning, plane selection and
    // drawing so a cached decoded image can be reused or released.
    fn draw_image(&mut self, image_data: RenderImageData<'_>, alpha_data: Option<&LumaData>) {
        let Some(plan) = self.plan_image(&image_data, alpha_data) else {
            let alpha = alpha_data.expect("only a mismatched alpha plane skips the plan");
            return self.draw_image_with_alpha_mask(image_data, alpha);
        };
        let owned_planes: Planes;
        let planes = if plan.needs_resize {
            owned_planes = self.resize_planes(&image_data, alpha_data, &plan);
            ImagePlanes::from(&owned_planes)
        } else if let Some(planes) = unscaled_planes(&image_data, alpha_data) {
            planes
        } else {
            let RenderImageData::Solid(solid) = &image_data else {
                unreachable!("only a solid image without alpha has no planes of its own");
            };
            owned_planes = Planes::Rgb(
                solid
                    .color
                    .repeat(solid.width as usize * solid.height as usize),
            );
            ImagePlanes::from(&owned_planes)
        };
        self.draw_planes(&plan, planes, None);
    }

    /// EVB: draw an image the slice decoded. Its whole pixmap is kept for later
    /// tiles at this zoom and replaces the decoded pixels in the cache. When
    /// resampled, the decoded pixels are released before expansion, as upstream
    /// releases them.
    fn draw_decoded(&mut self, decoded: Rc<DecodedRaster>, drawn_key: Option<(DrawnKey, Affine)>) {
        let image_data = RenderImageData::from(&decoded.image);
        let alpha_data = decoded.alpha.as_ref();
        let plan = match self.plan_image(&image_data, alpha_data) {
            Some(plan) if plan.whole => plan,
            _ => return self.draw_image(image_data, alpha_data),
        };
        if !plan.needs_resize {
            let planes = unscaled_planes(&image_data, alpha_data)
                .expect("a decoded image has its own planes");
            return self.draw_planes(&plan, planes, drawn_key);
        }
        let planes = self.resize_planes(&image_data, alpha_data, &plan);
        if let Some((key, _)) = drawn_key {
            self.global.image_cache.borrow_mut().release_decoded(key);
        }
        drop(decoded);
        self.draw_planes(&plan, ImagePlanes::from(&planes), drawn_key);
    }

    /// EVB: upstream's size and quality decisions for one image draw, or `None`
    /// when the alpha plane needs the separate mask path.
    fn plan_image(
        &self,
        image_data: &RenderImageData<'_>,
        alpha_data: Option<&LumaData>,
    ) -> Option<ImagePlan> {
        let cur_transform = *self.ctx.transform();
        let mut additional_transform = Affine::IDENTITY;

        let (x_scale, y_scale) = {
            let (x, y) = x_y_advances(&cur_transform);
            (x.length() as f32, y.length() as f32)
        };
        let img_width = image_data.width();
        let img_height = image_data.height();
        let interpolate = image_data.interpolate() || self.global.force_image_interpolation;

        if alpha_data.is_some_and(|a| {
            a.width != img_width
                || a.height != img_height
                || (a.interpolate || self.global.force_image_interpolation) != interpolate
        }) {
            return None;
        }

        let mut quality = if interpolate {
            ImageQuality::Medium
        } else {
            ImageQuality::Low
        };

        let mut may_have_transparency = alpha_data.is_some();
        let needs_resize = x_scale < 1.0 || y_scale < 1.0;
        let (new_width, new_height) = if needs_resize {
            let w = (img_width as f32 * x_scale)
                .ceil()
                .max(1.0)
                .min((u16::MAX / 2) as f32) as u32;
            let h = (img_height as f32 * y_scale)
                .ceil()
                .max(1.0)
                .min((u16::MAX / 2) as f32) as u32;
            if self.in_type3_glyph {
                quality = ImageQuality::High;
            }
            (w, h)
        } else {
            (img_width, img_height)
        };

        if needs_resize {
            additional_transform = Affine::scale_non_uniform(
                img_width as f64 / new_width as f64,
                img_height as f64 / new_height as f64,
            );
        }
        // Pad Type3 glyph images with transparent pixels so edge sampling doesn't make them look bold.
        let padded = self.in_type3_glyph;
        if padded {
            additional_transform *= Affine::translate((-2.0, -2.0));
            may_have_transparency = true;
        }

        // EVB: build the whole pixmap, as upstream does, unless it would exceed
        // the slice's image budget. Then expand only the pixels the target can
        // sample. Type 3 glyph images are always whole for their transparent border.
        let pixmap_bytes = (new_width as usize + 4) * (new_height as usize + 4) * 4;
        let whole = padded || self.global.image_cache.borrow().fits(pixmap_bytes);

        Some(ImagePlan {
            cur_transform,
            additional_transform,
            quality,
            may_have_transparency,
            needs_resize,
            source_size: (img_width, img_height),
            size: (new_width, new_height),
            padded,
            whole,
        })
    }

    /// EVB: expand `planes` (at the plan's drawn size) and draw them; a whole
    /// pixmap is retained under `drawn_key`.
    fn draw_planes(
        &mut self,
        plan: &ImagePlan,
        planes: ImagePlanes<'_>,
        drawn_key: Option<(DrawnKey, Affine)>,
    ) {
        let (img_width, img_height) = plan.size;
        let image_transform = plan.cur_transform * plan.additional_transform;
        let (x0, y0, x1, y1) = if plan.whole {
            (0, 0, img_width, img_height)
        } else {
            match self.visible_image_region(image_transform, img_width, img_height) {
                Some(region) => region,
                None => return,
            }
        };
        let mut rgba_data = planes.expand(self.global.level, img_width, x0, y0, x1, y1);
        let (mut pixmap_width, mut pixmap_height) = (x1 - x0, y1 - y0);

        if plan.padded {
            let mut padded_image = vec![];
            padded_image.extend(vec![0; (4 * pixmap_width as usize + 16) * 2]);

            for row in rgba_data.chunks_exact(pixmap_width as usize * 4) {
                padded_image.extend([0; 8]);
                padded_image.extend(row);
                padded_image.extend([0; 8]);
            }

            padded_image.extend(vec![0; (4 * pixmap_width as usize + 16) * 2]);
            pixmap_width += 4;
            pixmap_height += 4;

            rgba_data = padded_image;
        }

        let pixmap = Arc::new(Pixmap::from_parts(
            rgba_data,
            pixmap_width as u16,
            pixmap_height as u16,
            PixelMetadata {
                may_have_transparency: plan.may_have_transparency,
                ..Default::default()
            },
        ));
        if !plan.whole {
            // EVB: a partial pixmap starts at the crop corner.
            let crop = Affine::translate((f64::from(x0), f64::from(y0)));
            self.draw_pixmap(pixmap, plan.quality, image_transform * crop);
            return;
        }
        if let Some((key, scale)) = drawn_key {
            self.global.image_cache.borrow_mut().insert_drawn(
                key,
                DrawnImage {
                    pixmap: pixmap.clone(),
                    quality: plan.quality,
                    scale,
                    additional: plan.additional_transform,
                },
            );
        }
        self.draw_pixmap(
            pixmap,
            plan.quality,
            plan.cur_transform * plan.additional_transform,
        );
    }

    /// EVB: upstream's resampling branches, kept apart so the decoded source
    /// can be released before expansion.
    fn resize_planes(
        &self,
        image_data: &RenderImageData<'_>,
        alpha_data: Option<&LumaData>,
        plan: &ImagePlan,
    ) -> Planes {
        let (img_width, img_height) = plan.source_size;
        let (new_width, new_height) = plan.size;
        let scaler = &self.global.scaler;
        let resize = |data: &[u8], format| {
            resize_image_data(
                scaler, data, img_width, img_height, new_width, new_height, format,
            )
        };
        match (image_data, alpha_data) {
            (RenderImageData::Solid(solid), Some(alpha)) => {
                Planes::SolidAlpha(solid.color, resize(&alpha.data, ImagePixelFormat::Luma))
            }
            (RenderImageData::Luma(luma), None) => {
                Planes::Luma(resize(&luma.data, ImagePixelFormat::Luma))
            }
            (RenderImageData::Luma(luma), Some(alpha)) => {
                Planes::PremultipliedRgba(downscale_with_alpha::<1>(
                    self.global.level,
                    scaler,
                    &luma.data,
                    &alpha.data,
                    img_width,
                    img_height,
                    new_width,
                    new_height,
                ))
            }
            (RenderImageData::Rgb(rgb), Some(alpha)) => {
                Planes::PremultipliedRgba(downscale_with_alpha::<3>(
                    self.global.level,
                    scaler,
                    &rgb.data,
                    &alpha.data,
                    img_width,
                    img_height,
                    new_width,
                    new_height,
                ))
            }
            (RenderImageData::Rgb(rgb), None) => {
                Planes::Rgb(resize(&rgb.data, ImagePixelFormat::Rgb))
            }
            (RenderImageData::Solid(solid), None) => {
                // Upstream premultiplies this opaque RGBA8 (a no-op) and resamples it.
                let rgba = solid
                    .color
                    .repeat(solid.width as usize * solid.height as usize)
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
                    .collect::<Vec<_>>();
                Planes::PremultipliedRgba(resize(&rgba, ImagePixelFormat::PremultipliedRgba))
            }
        }
    }

    /// EVB: the image pixels `x0..x1, y0..y1` that can reach the target, padded
    /// by two pixels so neither the drawn rectangle's edge nor the sampler's
    /// edge extension falls inside the target. `None` when nothing is visible.
    fn visible_image_region(
        &self,
        image_transform: Affine,
        width: u32,
        height: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        const PAD: f64 = 2.0;
        let target = Rect::new(
            0.0,
            0.0,
            f64::from(self.ctx.width()),
            f64::from(self.ctx.height()),
        );
        let inverse = image_transform.inverse();
        if !inverse.is_finite() {
            return None;
        }
        let visible = inverse.transform_rect_bbox(target);
        let clamp = |value: f64, max: u32| value.clamp(0.0, f64::from(max)) as u32;
        let x0 = clamp((visible.x0 - PAD).floor(), width);
        let y0 = clamp((visible.y0 - PAD).floor(), height);
        let x1 = clamp((visible.x1 + PAD).ceil(), width);
        let y1 = clamp((visible.y1 + PAD).ceil(), height);
        (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
    }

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
            .fill_rect(&Rect::new(0.0, 0.0, width as f64, height as f64));
    }

    pub(super) fn draw_pdf_image<'a>(
        &mut self,
        image: hayro_interpret::Image<'a, '_>,
        props: ImageDrawProps<'a>,
    ) {
        let local = Rect::new(0.0, 0.0, image.width() as f64, image.height() as f64);
        if self.misses_target(props.transform.transform_rect_bbox(local)) {
            return;
        }

        self.apply_image_props(&props);
        let mut transform = props.transform;
        self.ctx.set_paint_transform(Affine::IDENTITY);
        self.ctx.set_aliasing_threshold(Some(1));

        let (x, y) = x_y_advances(&transform);
        let target_width = (x.length() * image.width() as f64).ceil() as u32;
        let target_height = (y.length() * image.height() as f64).ceil() as u32;

        match image {
            hayro_interpret::Image::Stencil(s) => {
                s.with_stencil(
                    |stencil, paint| {
                        transform *= Affine::scale_non_uniform(
                            stencil.scale_factors.0 as f64,
                            stencil.scale_factors.1 as f64,
                        );

                        match paint {
                            Paint::Color(c) => {
                                let color = c.to_rgba().to_rgba8();
                                let alpha = color[3];

                                let blend_mode = self.ctx.blend_mode();
                                let push_layer =
                                    alpha != 255 || blend_mode != peniko::BlendMode::default();
                                self.ctx.set_transform(transform);
                                if push_layer {
                                    self.ctx.push_layer(
                                        None,
                                        Some(blend_mode),
                                        Some(alpha as f32 / 255.0),
                                        None,
                                        None,
                                    );
                                }
                                let old_rule = *self.ctx.fill_rule();
                                self.ctx.set_fill_rule(Fill::NonZero);

                                self.draw_image(
                                    RenderImageData::Solid(SolidColorImage {
                                        color: [color[0], color[1], color[2]],
                                        width: stencil.width,
                                        height: stencil.height,
                                        interpolate: stencil.interpolate,
                                    }),
                                    Some(&stencil),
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
                                    stencil.width as f64,
                                    stencil.height as f64,
                                );
                                let mask_pix = {
                                    let rgb_bytes = ImageData::Rgb(RgbData {
                                        data: vec![
                                            255;
                                            stencil.width as usize
                                                * stencil.height as usize
                                                * 3
                                        ],
                                        width: stencil.width,
                                        height: stencil.height,
                                        interpolate: stencil.interpolate,
                                        scale_factors: stencil.scale_factors,
                                    });
                                    let mut ctx = self.child_context(width, height);
                                    let mut sub_renderer = Renderer::new(&mut ctx, self.global);
                                    let mut sub_pix = Pixmap::new(width, height);
                                    sub_renderer.ctx.set_transform(transform);
                                    sub_renderer.draw_image(
                                        RenderImageData::from(&rgb_bytes),
                                        Some(&stencil),
                                    );
                                    sub_renderer.ctx.flush();
                                    let mut resources = vello_cpu::Resources::default();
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
                        };
                    },
                    Some((target_width, target_height)),
                );
            }
            hayro_interpret::Image::Raster(r) => {
                // EVB: when the image's pixels cannot depend on the draw site,
                // draw the pixmap an earlier tile built at this zoom, or reuse
                // the decoded image. Otherwise decode as upstream does.
                let target = (target_width, target_height);
                let key = self.global.image_cache.borrow().key(&r, target);
                let drawn_key = key.map(|key| DrawnKey::new(key, transform, self.in_type3_glyph));
                let drawn =
                    drawn_key.and_then(|key| self.global.image_cache.borrow_mut().drawn(key));
                if let Some(drawn) = drawn {
                    let image_transform = transform * drawn.scale;
                    self.draw_pixmap(
                        drawn.pixmap.clone(),
                        drawn.quality,
                        image_transform * drawn.additional,
                    );
                    self.ctx
                        .set_aliasing_threshold(self.global.aliasing_threshold);
                    return;
                }
                let cached = key.and_then(|key| self.global.image_cache.borrow_mut().decoded(key));
                let decoded = match cached {
                    Some(decoded) => decoded,
                    None => {
                        let mut decoded = None;
                        r.with_rgba(
                            |image, alpha| decoded = Some(DecodedRaster { image, alpha }),
                            Some(target),
                        );
                        let Some(decoded) = decoded else {
                            self.ctx
                                .set_aliasing_threshold(self.global.aliasing_threshold);
                            return;
                        };
                        match key {
                            Some(key) => self
                                .global
                                .image_cache
                                .borrow_mut()
                                .insert_decoded(key, decoded),
                            None => Rc::new(decoded),
                        }
                    }
                };
                let (sx, sy) = decoded.image.scale_factors();
                let scale = Affine::scale_non_uniform(sx as f64, sy as f64);
                transform *= scale;
                self.ctx.set_transform(transform);
                self.draw_decoded(decoded, drawn_key.map(|key| (key, scale)));
            }
        }

        self.ctx
            .set_aliasing_threshold(self.global.aliasing_threshold);
    }
}

/// EVB: an unresampled image's own planes, borrowed; `None` for a solid
/// color without alpha, which upstream expands from the color alone.
fn unscaled_planes<'p>(
    image_data: &RenderImageData<'p>,
    alpha_data: Option<&'p LumaData>,
) -> Option<ImagePlanes<'p>> {
    Some(match (image_data, alpha_data) {
        (RenderImageData::Solid(solid), Some(alpha)) => {
            ImagePlanes::SolidAlpha(solid.color, &alpha.data)
        }
        (RenderImageData::Luma(luma), None) => ImagePlanes::Luma(&luma.data),
        (RenderImageData::Luma(luma), Some(alpha)) => {
            ImagePlanes::LumaAlpha(&luma.data, &alpha.data)
        }
        (RenderImageData::Rgb(rgb), None) => ImagePlanes::Rgb(&rgb.data),
        (RenderImageData::Rgb(rgb), Some(alpha)) => ImagePlanes::RgbAlpha(&rgb.data, &alpha.data),
        (RenderImageData::Solid(_), None) => return None,
    })
}

trait Splat4thExt {
    fn splat_4th(self) -> Self;
}

impl<S: Simd> Splat4thExt for u8x32<S> {
    #[inline(always)]
    fn splat_4th(self) -> Self {
        [
            self[3], self[3], self[3], self[3], self[7], self[7], self[7], self[7], self[11],
            self[11], self[11], self[11], self[15], self[15], self[15], self[15], self[19],
            self[19], self[19], self[19], self[23], self[23], self[23], self[23], self[27],
            self[27], self[27], self[27], self[31], self[31], self[31], self[31],
        ]
        .simd_into(self.simd)
    }
}

// EVB: the resampling helpers borrow their input.
fn resize_image_data(
    scaler: &Scaler,
    data: &[u8],
    src_width: u32,
    src_height: u32,
    new_width: u32,
    new_height: u32,
    pixel_format: ImagePixelFormat,
) -> Vec<u8> {
    match pixel_format {
        ImagePixelFormat::Luma => resize_image_data_impl::<1>(
            scaler,
            data,
            src_width,
            src_height,
            new_width,
            new_height,
            |scaler, source_size, target_size| {
                scaler.plan_planar_resampling(source_size, target_size)
            },
        ),
        ImagePixelFormat::Rgb => resize_image_data_impl::<3>(
            scaler,
            data,
            src_width,
            src_height,
            new_width,
            new_height,
            |scaler, source_size, target_size| scaler.plan_rgb_resampling(source_size, target_size),
        ),
        ImagePixelFormat::PremultipliedRgba => resize_image_data_impl::<4>(
            scaler,
            data,
            src_width,
            src_height,
            new_width,
            new_height,
            |scaler, source_size, target_size| {
                scaler.plan_rgba_resampling(source_size, target_size, false)
            },
        ),
    }
}

fn resize_image_data_impl<const N: usize>(
    scaler: &Scaler,
    data: &[u8],
    src_width: u32,
    src_height: u32,
    new_width: u32,
    new_height: u32,
    plan: impl FnOnce(&Scaler, ImageSize, ImageSize) -> Result<Arc<Resampling<u8, N>>, PicScaleError>,
) -> Vec<u8> {
    let source_size = ImageSize::new(src_width as usize, src_height as usize);
    let target_size = ImageSize::new(new_width as usize, new_height as usize);
    let src =
        ImageStore::<u8, N>::from_slice(data, src_width as usize, src_height as usize).unwrap();
    let mut out = vec![0; new_width as usize * new_height as usize * N];
    let mut dst =
        ImageStoreMut::<u8, N>::from_slice(&mut out, new_width as usize, new_height as usize)
            .unwrap();
    let plan = plan(scaler, source_size, target_size).unwrap();
    plan.resample(&src, &mut dst).unwrap();
    out
}

fn downscale_with_alpha<const N: usize>(
    level: Level,
    scaler: &Scaler,
    color: &[u8],
    alpha: &[u8],
    src_width: u32,
    src_height: u32,
    new_width: u32,
    new_height: u32,
) -> Vec<u8> {
    let mut color = color.to_vec();
    premultiply_with_alpha::<N>(level, &mut color, alpha);

    let color_format = if N == 1 {
        ImagePixelFormat::Luma
    } else {
        ImagePixelFormat::Rgb
    };
    let color = resize_image_data(
        scaler,
        &color,
        src_width,
        src_height,
        new_width,
        new_height,
        color_format,
    );
    let alpha = resize_image_data(
        scaler,
        alpha,
        src_width,
        src_height,
        new_width,
        new_height,
        ImagePixelFormat::Luma,
    );

    color
        .as_chunks::<N>()
        .0
        .iter()
        .zip(alpha)
        .flat_map(|(pixel, a)| match pixel.as_slice() {
            [g] => [*g, *g, *g, a],
            [r, g, b] => [*r, *g, *b, a],
            _ => unreachable!(),
        })
        .collect()
}

fn premultiply_with_alpha<const N: usize>(level: Level, color: &mut [u8], alpha: &[u8]) {
    let simd_pixels = alpha.len() / 32 * 32;
    let (simd_color, tail_color) = color.split_at_mut(simd_pixels * N);
    let (simd_alpha, tail_alpha) = alpha.split_at(simd_pixels);

    #[inline(always)]
    fn premultiply_luma_simd<S: Simd>(simd: S, luma: &mut [u8], alpha: &[u8]) {
        for (luma, alpha) in luma
            .as_chunks_mut::<32>()
            .0
            .iter_mut()
            .zip(alpha.as_chunks::<32>().0)
        {
            let premultiplied = normalized_mul(
                simd,
                u8x32::from_slice(simd, luma),
                u8x32::from_slice(simd, alpha),
            );
            premultiplied.store_slice(luma);
        }
    }

    #[inline(always)]
    fn premultiply_rgb_simd<S: Simd>(simd: S, rgb: &mut [u8], alpha: &[u8]) {
        const ALPHA_INDICES: [[u8; 16]; 3] = [
            [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5],
            [5, 5, 6, 6, 6, 7, 7, 7, 8, 8, 8, 9, 9, 9, 10, 10],
            [
                10, 11, 11, 11, 12, 12, 12, 13, 13, 13, 14, 14, 14, 15, 15, 15,
            ],
        ];

        let [i0, i1, i2] = ALPHA_INDICES;
        let (i0, i1, i2) = (i0.simd_into(simd), i1.simd_into(simd), i2.simd_into(simd));

        for (rgb, alpha) in rgb
            .as_chunks_mut::<96>()
            .0
            .iter_mut()
            .zip(alpha.as_chunks::<32>().0)
        {
            let (low, high) = simd.split_u8x32(u8x32::from_slice(simd, alpha));
            let alphas = [
                simd.combine_u8x16(
                    simd.swizzle_dyn_u8x16(low, i0),
                    simd.swizzle_dyn_u8x16(low, i1),
                ),
                simd.combine_u8x16(
                    simd.swizzle_dyn_u8x16(low, i2),
                    simd.swizzle_dyn_u8x16(high, i0),
                ),
                simd.combine_u8x16(
                    simd.swizzle_dyn_u8x16(high, i1),
                    simd.swizzle_dyn_u8x16(high, i2),
                ),
            ];

            for (rgb, alpha) in rgb.as_chunks_mut::<32>().0.iter_mut().zip(alphas) {
                normalized_mul(simd, u8x32::from_slice(simd, rgb), alpha).store_slice(rgb);
            }
        }
    }

    if N == 1 {
        fearless_simd::dispatch!(level, simd => premultiply_luma_simd(simd, simd_color, simd_alpha));
    } else {
        fearless_simd::dispatch!(level, simd => premultiply_rgb_simd(simd, simd_color, simd_alpha));
    }

    for (pixel, a) in tail_color.as_chunks_mut::<N>().0.iter_mut().zip(tail_alpha) {
        for c in pixel {
            *c = div_255(u16::from(*c) * u16::from(*a)) as u8;
        }
    }
}

fn premultiply_rgba(level: Level, data: &mut [u8]) {
    let simd_len = data.len() / 32 * 32;
    let (simd_data, tail) = data.split_at_mut(simd_len);

    #[inline(always)]
    fn premultiply_rgba_simd<S: Simd>(simd: S, data: &mut [u8]) {
        let alpha_lanes: mask8x32<S> = [
            0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0,
            -1, 0, 0, 0, -1,
        ]
        .simd_into(simd);
        for chunk in data.as_chunks_mut::<32>().0 {
            let rgba = u8x32::from_slice(simd, chunk);
            let premultiplied = normalized_mul(simd, rgba, rgba.splat_4th());
            alpha_lanes.select(rgba, premultiplied).store_slice(chunk);
        }
    }

    fearless_simd::dispatch!(level, simd => premultiply_rgba_simd(simd, simd_data));

    for pixel in tail.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        pixel[0] = div_255(u16::from(pixel[0]) * alpha) as u8;
        pixel[1] = div_255(u16::from(pixel[1]) * alpha) as u8;
        pixel[2] = div_255(u16::from(pixel[2]) * alpha) as u8;
    }
}

#[inline(always)]
fn normalized_mul<S: Simd>(simd: S, a: u8x32<S>, b: u8x32<S>) -> u8x32<S> {
    let (a_low, a_high) = simd.widen_u8x32(a);
    let (b_low, b_high) = simd.widen_u8x32(b);
    simd.narrow_u16x16((a_low * b_low).div_255(), (a_high * b_high).div_255())
}

trait Div255Ext {
    fn div_255(self) -> Self;
}

impl<S: Simd> Div255Ext for u16x16<S> {
    #[inline(always)]
    fn div_255(self) -> Self {
        (self + Self::splat(self.simd, 255)) >> 8
    }
}

#[inline(always)]
const fn div_255(value: u16) -> u16 {
    (value + 255) >> 8
}
