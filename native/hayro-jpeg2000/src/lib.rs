/*!
A memory-safe, pure-Rust JPEG 2000 decoder.

`hayro-jpeg2000` can decode both raw JPEG 2000 codestreams (`.j2c`) and images wrapped
inside the JP2 container format. The decoder supports the vast majority of features
defined in the JPEG2000 core coding system (ISO/IEC 15444-1) as well as some color
spaces from the extensions (ISO/IEC 15444-2). There are still some missing pieces
for some "obscure" features, but all features that actually commonly appear in real-life
images should be supported (if not, please open an issue!).

The decoder abstracts away most of the internal complexity of JPEG2000
and yields decoded image components, which can be inspected directly or packed
into a simple 8-bit image with either greyscale, RGB, CMYK or an ICC-based color
space.

# Example
```rust,no_run
use hayro_jpeg2000::{DecodeSettings, DecoderContext, Image};

let data = std::fs::read("image.jp2").unwrap();
let image = Image::new(&data, &DecodeSettings::default()).unwrap();

println!(
    "{}x{} image in {:?} with alpha={}",
    image.width(),
    image.height(),
    image.color_space(),
    image.has_alpha(),
);

let mut ctx = DecoderContext::default();
let decoded = image.decode(&mut ctx).unwrap();
let bitmap = decoded.data_u8().unwrap();
```

If you want to see a more comprehensive example, please take a look
at the example in [GitHub](https://github.com/LaurenzV/hayro/blob/main/hayro-jpeg2000/examples/png.rs),
which shows you the main steps needed to convert a JPEG2000 image into PNG for example.

# Testing
The decoder has been tested against 20.000+ images scraped from random PDFs
on the internet and also passes a large part of the `OpenJPEG` test suite. So you
can expect the crate to perform decently in terms of decoding correctness.

# Performance
A decent amount of effort has already been put into optimizing this crate
(both in terms of raw performance but also memory allocations). However, there
are some more important optimizations that have not been implemented yet, so
there is definitely still room for improvement (and I am planning on implementing
them eventually).

Overall, you should expect this crate to have worse performance than `OpenJPEG`,
but the difference gap should not be too large.

# Safety
By default, the crate has the `simd` feature enabled, which uses the
[`fearless_simd`](https://github.com/linebender/fearless_simd) crate to accelerate
important parts of the pipeline. If you want to eliminate any usage of unsafe
in this crate as well as its dependencies, you can simply disable this
feature, at the cost of worse decoding performance. Unsafe code is forbidden
via a crate-level attribute.

The crate is `no_std` compatible but requires an allocator to be available.
*/

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![forbid(missing_docs)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{bail, err};
use crate::j2c::Header;
use crate::jp2::ImageBoxes;
use crate::jp2::cdef::{ChannelAssociation, ChannelType};
use crate::jp2::cmap::ComponentMappingType;
use crate::jp2::colr::{CieLab, EnumeratedColorspace};
use crate::jp2::icc::ICCMetadata;

mod cancel;
pub mod error;
pub(crate) mod math;
mod sync;

use cancel::{CHUNK, Cancel};
pub use cancel::{CancelCheck, CancelHandle};

use crate::math::{Level, SIMD_WIDTH, Simd, dispatch, f32x8};
pub use error::{
    Cancelled, ColorError, DecodeError, DecodingError, FormatError, MarkerError, Result, TileError,
    ValidationError,
};
pub use j2c::{ComponentData, DecoderContext};
pub use jp2::DecodedImage;

#[cfg(feature = "image")]
pub mod integration;
mod j2c;
mod jp2;
pub(crate) mod reader;

pub(crate) const JP2_MAGIC: &[u8] = b"\x00\x00\x00\x0C\x6A\x50\x20\x20";
pub(crate) const CODESTREAM_MAGIC: &[u8] = b"\xFF\x4F\xFF\x51";

/// Settings to apply during decoding.
#[derive(Debug, Clone)]
pub struct DecodeSettings {
    /// Whether to resolve palette indices to colors instead of returning them as grayscale.
    pub resolve_palette_indices: bool,
    /// Whether to reject malformed input instead of decoding it leniently.
    pub strict: bool,
    /// A hint for the target resolution that the image should be decoded at.
    pub target_resolution: Option<(u32, u32)>,
    /// A check for cancelling decoding.
    pub cancel: Option<CancelHandle>,
}

impl Default for DecodeSettings {
    fn default() -> Self {
        Self {
            resolve_palette_indices: true,
            strict: false,
            target_resolution: None,
            cancel: None,
        }
    }
}

/// A JPEG2000 image or codestream.
pub struct Image<'a> {
    pub(crate) codestream: &'a [u8],
    pub(crate) header: Header,
    pub(crate) boxes: ImageBoxes,
    pub(crate) settings: DecodeSettings,
    pub(crate) has_alpha: bool,
    pub(crate) color_space: ColorSpace,
    pub(crate) max_pixels: Option<u64>,
}

impl<'a> Image<'a> {
    /// Try to create a new JPEG2000 image from the given data.
    pub fn new(data: &'a [u8], settings: &DecodeSettings) -> Result<Self> {
        if data.starts_with(JP2_MAGIC) {
            jp2::parse(data, settings.clone())
        } else if data.starts_with(CODESTREAM_MAGIC) {
            j2c::parse(data, settings, None)
        } else {
            err!(FormatError::InvalidSignature)
        }
    }

    /// Try to create a new image from a raw codestream with the given number of colour channels.
    pub fn from_codestream(
        data: &'a [u8],
        color_channels: u8,
        settings: &DecodeSettings,
    ) -> Result<Self> {
        if data.starts_with(CODESTREAM_MAGIC) {
            j2c::parse(data, settings, Some(color_channels))
        } else {
            err!(FormatError::InvalidSignature)
        }
    }

    /// Whether the image has an alpha channel.
    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    /// The color space of the image.
    pub fn color_space(&self) -> &ColorSpace {
        &self.color_space
    }

    /// The width of the image.
    pub fn width(&self) -> u32 {
        self.header.size_data.image_width()
    }

    /// The height of the image.
    pub fn height(&self) -> u32 {
        self.header.size_data.image_height()
    }

    /// The original bit depth of the image.
    pub fn original_bit_depth(&self) -> u8 {
        // Assumes all components share the same precision.
        self.header.component_infos[0].size_info.precision
    }

    /// Limit the decoded pixel count (`width * height` at the requested resolution)
    /// that this image may allocate before decoding starts.
    pub fn with_max_pixels(mut self, max_pixels: u64) -> Self {
        self.max_pixels = Some(max_pixels);
        self
    }

    fn check_pixel_budget(&self) -> Result<()> {
        if let Some(limit) = self.max_pixels {
            let pixels = u64::from(self.width())
                .checked_mul(u64::from(self.height()))
                .ok_or(ValidationError::ImageTooLarge)?;
            if pixels > limit {
                bail!(ValidationError::ImageTooLarge);
            }
        }
        Ok(())
    }

    /// Decode the image and return its decoded components.
    pub fn decode<'b>(
        &'a self,
        decoder_context: &'b mut DecoderContext<'a>,
    ) -> Result<DecodedImage<'b>> {
        self.check_pixel_budget()?;
        let settings = &self.settings;
        let cancel = Cancel(settings.cancel.as_ref());
        j2c::decode(self.codestream, &self.header, decoder_context, cancel)?;
        let mut decoded_image = DecodedImage {
            decoded_components: &mut decoder_context.channel_data,
            boxes: self.boxes.clone(),
            cancel,
        };

        if settings.resolve_palette_indices {
            let components = core::mem::take(decoded_image.decoded_components);
            *decoded_image.decoded_components =
                resolve_palette_indices(components, &decoded_image.boxes, cancel)?;
        }

        if let Some(cdef) = &decoded_image.boxes.channel_definition {
            // Assumes each component is referenced only once.
            let mut components = core::mem::take(decoded_image.decoded_components)
                .into_iter()
                .zip(
                    cdef.channel_definitions
                        .iter()
                        .map(|c| match c._association {
                            ChannelAssociation::WholeImage => u16::MAX,
                            ChannelAssociation::Colour(c) => c,
                        }),
                )
                .collect::<Vec<_>>();
            components.sort_by_key(|c1| c1.1);
            *decoded_image.decoded_components = components.into_iter().map(|c| c.0).collect();
        }

        // Assumes all components share the same bit depth.
        let bit_depth = decoded_image.decoded_components[0].bit_depth;
        convert_color_space(&mut decoded_image, bit_depth)?;

        Ok(decoded_image)
    }

    /// Decode raw color components matching Poppler/OpenJPEG 2.5.4 sample semantics.
    ///
    /// Returns `Ok(None)` when the image uses an unsupported variant (e-sYCC,
    /// palette, subsampling, non-{1,8,16} precision, signed non-8-bit, non-trailing
    /// alpha, or mismatched component count).
    pub fn decode_poppler_8bit(
        &'a self,
        expected_width: u32,
        expected_height: u32,
        expected_components: u8,
    ) -> Result<Option<Vec<u8>>> {
        self.check_pixel_budget()?;
        let components = usize::from(expected_components);
        let num_comps = self.header.component_infos.len();

        if self.boxes.palette.is_some()
            || matches!(
                self.boxes
                    .color_specification
                    .as_ref()
                    .map(|c| &c.color_space),
                Some(jp2::colr::ColorSpace::Enumerated(
                    EnumeratedColorspace::EsYcc
                ))
            )
            || (num_comps != components && num_comps != components + 1)
        {
            return Ok(None);
        }

        // Compute component mapping & alpha flags matching OpenJPEG's opj_jp2_apply_cdef.
        let mut comp_order: Vec<usize> = (0..num_comps).collect();
        let mut is_alpha = vec![false; num_comps];
        if let Some(cdef) = &self.boxes.channel_definition {
            let mut defs = cdef.channel_definitions.clone();
            for i in 0..defs.len() {
                let cn = defs[i].channel_index as usize;
                if cn >= num_comps {
                    continue;
                }
                let alpha = defs[i].channel_type == ChannelType::Opacity;
                match defs[i]._association {
                    ChannelAssociation::WholeImage => {
                        is_alpha[cn] = alpha;
                    }
                    ChannelAssociation::Colour(asoc) => {
                        let acn = asoc.saturating_sub(1) as usize;
                        if acn >= num_comps {
                            continue;
                        }
                        if cn != acn && !alpha {
                            comp_order.swap(cn, acn);
                            is_alpha.swap(cn, acn);
                            for def in defs.iter_mut().skip(i + 1) {
                                if def.channel_index as usize == cn {
                                    def.channel_index = acn as u16;
                                } else if def.channel_index as usize == acn {
                                    def.channel_index = cn as u16;
                                }
                            }
                        }
                        is_alpha[cn] = alpha;
                    }
                }
            }
        }

        if num_comps != components && !is_alpha[components] {
            return Ok(None);
        }

        for i in 0..components {
            if is_alpha[i] {
                return Ok(None);
            }
            let info = &self.header.component_infos[comp_order[i]].size_info;
            if info.horizontal_resolution != 1
                || info.vertical_resolution != 1
                || !matches!(info.precision, 1 | 8 | 16)
                || (info.is_signed && info.precision != 8)
            {
                return Ok(None);
            }
        }

        if self.width() != expected_width || self.height() != expected_height {
            bail!(ValidationError::InvalidDimensions);
        }

        let mut needed = vec![false; num_comps];
        for &c in &comp_order[..components] {
            needed[c] = true;
        }
        // MCT operates on codestream components 0..3 regardless of cdef ordering.
        if self.header.global_coding_style.mct {
            for slot in needed.iter_mut().take(3) {
                *slot = true;
            }
        }
        let can_fuse_mct = components == 3
            && comp_order[0] == 0
            && comp_order[1] == 1
            && comp_order[2] == 2
            && self.header.component_infos[0].size_info.precision == 8
            && self.header.component_infos[1].size_info.precision == 8
            && self.header.component_infos[2].size_info.precision == 8;
        let mut ctx = DecoderContext::default();
        let cancel = Cancel(self.settings.cancel.as_ref());
        let deferred_mct = j2c::decode_raw(
            self.codestream,
            &self.header,
            &mut ctx,
            cancel,
            false,
            Some(&needed),
            can_fuse_mct,
        )?;

        let n = (expected_width as usize)
            .checked_mul(expected_height as usize)
            .ok_or(ValidationError::ImageTooLarge)?;
        let out_len = n
            .checked_mul(components)
            .ok_or(ValidationError::ImageTooLarge)?;
        let mut out = Vec::new();
        out.try_reserve_exact(out_len)
            .map_err(|_| ValidationError::ImageTooLarge)?;
        out.resize(out_len, 0_u8);

        #[inline(always)]
        fn to_poppler_byte(v: f32, prec: u8, sgnd: bool, irreversible: bool) -> u8 {
            let mut val: i32 = if irreversible {
                if v > i32::MAX as f32 {
                    i32::MAX
                } else if v < i32::MIN as f32 {
                    i32::MIN
                } else {
                    v.round_ties_even() as i32
                }
            } else {
                v as i32
            };
            let (min_c, max_c, dc) = if sgnd {
                (-(1_i32 << (prec - 1)), (1_i32 << (prec - 1)) - 1, 0_i32)
            } else {
                (0_i32, ((1_u32 << prec) - 1) as i32, 1_i32 << (prec - 1))
            };
            val = val.saturating_add(dc).clamp(min_c, max_c);
            if sgnd {
                val += 128;
            }
            if prec == 16 {
                val = (val + 128) >> 8;
            } else if prec == 1 {
                val *= 128;
            }
            val.clamp(0, 255) as u8
        }

        if components == 1 {
            let c0 = comp_order[0];
            let info = &self.header.component_infos[c0];
            let prec = info.size_info.precision;
            let sgnd = info.size_info.is_signed;
            let irrev = info.wavelet_transform() == j2c::WaveletTransform::Irreversible97;
            let s0 = ctx.channel_data[c0].samples();
            let start = if prec == 8 {
                if irrev {
                    math::pack_poppler_8bit_gray_simd::<true>(s0, &mut out)
                } else {
                    math::pack_poppler_8bit_gray_simd::<false>(s0, &mut out)
                }
            } else {
                0
            };
            for (dst, &v) in out[start..].iter_mut().zip(s0[start..].iter()) {
                *dst = to_poppler_byte(v, prec, sgnd, irrev);
            }
        } else {
            let c0 = comp_order[0];
            let c1 = comp_order[1];
            let c2 = comp_order[2];
            let i0 = &self.header.component_infos[c0];
            let i1 = &self.header.component_infos[c1];
            let i2 = &self.header.component_infos[c2];
            let p0 = i0.size_info.precision;
            let p1 = i1.size_info.precision;
            let p2 = i2.size_info.precision;
            let sg0 = i0.size_info.is_signed;
            let sg1 = i1.size_info.is_signed;
            let sg2 = i2.size_info.is_signed;
            let ir0 = i0.wavelet_transform() == j2c::WaveletTransform::Irreversible97;
            let ir1 = i1.wavelet_transform() == j2c::WaveletTransform::Irreversible97;
            let ir2 = i2.wavelet_transform() == j2c::WaveletTransform::Irreversible97;
            let s0 = ctx.channel_data[c0].samples();
            let s1 = ctx.channel_data[c1].samples();
            let s2 = ctx.channel_data[c2].samples();
            if let Some(mct_transform) = deferred_mct {
                match mct_transform {
                    j2c::WaveletTransform::Irreversible97 => {
                        math::pack_poppler_8bit_rgb_mct_simd::<true>(s0, s1, s2, &mut out);
                    }
                    j2c::WaveletTransform::Reversible53 => {
                        math::pack_poppler_8bit_rgb_mct_simd::<false>(s0, s1, s2, &mut out);
                    }
                }
            } else {
                let start = if p0 == 8 && p1 == 8 && p2 == 8 && ir0 == ir1 && ir1 == ir2 {
                    if ir0 {
                        math::pack_poppler_8bit_rgb_simd::<true>(s0, s1, s2, &mut out)
                    } else {
                        math::pack_poppler_8bit_rgb_simd::<false>(s0, s1, s2, &mut out)
                    }
                } else {
                    0
                };
                for (((dst, &v0), &v1), &v2) in out[start * 3..]
                    .chunks_exact_mut(3)
                    .zip(s0[start..].iter())
                    .zip(s1[start..].iter())
                    .zip(s2[start..].iter())
                {
                    dst[0] = to_poppler_byte(v0, p0, sg0, ir0);
                    dst[1] = to_poppler_byte(v1, p1, sg1, ir1);
                    dst[2] = to_poppler_byte(v2, p2, sg2, ir2);
                }
            }
        }

        Ok(Some(out))
    }
}

pub(crate) fn resolve_alpha_and_color_space(
    boxes: &ImageBoxes,
    header: &Header,
    settings: &DecodeSettings,
) -> Result<(ColorSpace, bool)> {
    let mut num_components = header.component_infos.len();

    if settings.resolve_palette_indices
        && let Some(palette_box) = &boxes.palette
    {
        num_components = palette_box.columns.len();
    }

    let mut has_alpha = false;

    if let Some(cdef) = &boxes.channel_definition {
        let last = cdef.channel_definitions.last().unwrap();
        has_alpha = last.channel_type == ChannelType::Opacity;
    }

    let mut color_space = get_color_space(boxes, num_components)?;

    if !settings.resolve_palette_indices && boxes.palette.is_some() {
        has_alpha = false;
        color_space = ColorSpace::Gray;
    }

    let actual_num_components = header.component_infos.len();

    if boxes.palette.is_none()
        && actual_num_components
            != (color_space.num_channels() + if has_alpha { 1 } else { 0 }) as usize
    {
        if !settings.strict
            && actual_num_components == color_space.num_channels() as usize + 1
            && !has_alpha
        {
            // Treat one extra component as alpha (OpenJPEG test orb-blue10-lin-j2k).
            has_alpha = true;
        } else {
            if actual_num_components == 1 || (actual_num_components == 2 && has_alpha) {
                color_space = ColorSpace::Gray;
            } else if actual_num_components == 3 {
                color_space = ColorSpace::RGB;
            } else if actual_num_components == 4 {
                if has_alpha {
                    color_space = ColorSpace::RGB;
                } else {
                    color_space = ColorSpace::CMYK;
                }
            } else {
                color_space = ColorSpace::Unknown {
                    num_channels: u8::try_from(actual_num_components - usize::from(has_alpha))
                        .map_err(|_| ValidationError::TooManyChannels)?,
                };
            }
        }
    }

    Ok((color_space, has_alpha))
}

/// The color space of the image.
#[derive(Debug, Clone)]
pub enum ColorSpace {
    /// A grayscale image.
    Gray,
    /// An RGB image.
    RGB,
    /// A CMYK image.
    CMYK,
    /// An unknown color space.
    Unknown {
        /// The number of channels of the color space.
        num_channels: u8,
    },
    /// An image based on an ICC profile.
    Icc {
        /// The raw data of the ICC profile.
        profile: Vec<u8>,
        /// The number of channels used by the ICC profile.
        num_channels: u8,
    },
}

impl ColorSpace {
    /// Return the number of expected channels for the color space.
    pub fn num_channels(&self) -> u8 {
        match self {
            Self::Gray => 1,
            Self::RGB => 3,
            Self::CMYK => 4,
            Self::Unknown { num_channels } => *num_channels,
            Self::Icc {
                num_channels: num_components,
                ..
            } => *num_components,
        }
    }
}

/// A bitmap storing the decoded result of the image.
pub struct Bitmap {
    /// The color space of the image.
    pub color_space: ColorSpace,
    /// The interleaved 8-bit samples, with the alpha channel last.
    pub data: Vec<u8>,
    /// Whether the image has an alpha channel.
    pub has_alpha: bool,
    /// The width of the image.
    pub width: u32,
    /// The height of the image.
    pub height: u32,
    /// The original bit depth of the image.
    pub original_bit_depth: u8,
}

impl DecodedImage<'_> {
    /// The decoded components of the image.
    pub fn components(&self) -> &[ComponentData] {
        self.decoded_components
    }

    /// Return the decoded image as interleaved unsigned 8-bit sample data.
    pub fn data_u8(&self) -> core::result::Result<Vec<u8>, Cancelled> {
        let components = self.components();
        let buffer_size = components[0]
            .samples()
            .len()
            .checked_mul(components.len())
            .ok_or(Cancelled)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(buffer_size).map_err(|_| Cancelled)?;
        buf.resize(buffer_size, 0);
        self.store_u8_into(&mut buf)?;

        Ok(buf)
    }

    /// Store the decoded image as interleaved 8-bit samples into `buf`, which must fit exactly.
    pub fn store_u8_into(&self, buf: &mut [u8]) -> core::result::Result<(), Cancelled> {
        interleave_and_convert(self, buf)
    }
}

fn interleave_and_convert(
    image: &DecodedImage<'_>,
    buf: &mut [u8],
) -> core::result::Result<(), Cancelled> {
    let cancel = image.cancel;
    let components = &*image.decoded_components;
    let num_components = components.len();

    let mut all_same_bit_depth = Some(components[0].bit_depth);

    for component in components.iter().skip(1) {
        if Some(component.bit_depth) != all_same_bit_depth {
            all_same_bit_depth = None;
        }
    }

    let max_len = components[0].container.truncated().len();

    let mut output_iter = buf.iter_mut();

    fn to_u8_scale(bit_depth: u8) -> f32 {
        255.0 / ((1_u32 << bit_depth) - 1) as f32
    }

    if let Some(bit_depth) = all_same_bit_depth
        && num_components <= 4
    {
        let scale = to_u8_scale(bit_depth);
        let max_len = max_len.min(buf.len() / num_components);
        dispatch!(Level::new(), simd => {
            let mut start = 0;
            while start < max_len {
                cancel.check()?;

                let end = (start + CHUNK).min(max_len);
                let plane = |c: usize| &components[c].container[start..end];
                let out = &mut buf[start * num_components..end * num_components];
                match num_components {
                    1 => interleave_to_u8_impl(simd, [plane(0)], scale, out),
                    2 => interleave_to_u8_impl(simd, [plane(0), plane(1)], scale, out),
                    3 => interleave_to_u8_impl(simd, [plane(0), plane(1), plane(2)], scale, out),
                    4 => interleave_to_u8_impl(
                        simd,
                        [plane(0), plane(1), plane(2), plane(3)],
                        scale,
                        out,
                    ),
                    _ => unreachable!(),
                }
                start = end;
            }
            Ok::<(), Cancelled>(())
        })?;
    } else {
        let scales = components
            .iter()
            .map(|c| to_u8_scale(c.bit_depth))
            .collect::<Vec<_>>();

        for sample in 0..max_len {
            if sample % CHUNK == 0 {
                cancel.check()?;
            }

            for (channel, scale) in components.iter().zip(&scales) {
                *output_iter.next().unwrap() = math::round_to_u8(channel.container[sample] * scale);
            }
        }
    }

    Ok(())
}

#[inline(always)]
fn interleave_to_u8_impl<S: Simd, const N: usize>(
    simd: S,
    planes: [&[f32]; N],
    scale: f32,
    out: &mut [u8],
) {
    let pixels = planes
        .iter()
        .map(|plane| plane.len())
        .fold(out.len() / N, usize::min);
    let blocks = pixels / 16 * 16;
    let (out, tail) = out[..pixels * N].split_at_mut(blocks * N);
    let plane = |c: usize| planes[c][..blocks].as_chunks::<16>().0;

    match N {
        1 => {
            for (out, c0) in out.as_chunks_mut::<16>().0.iter_mut().zip(plane(0)) {
                math::round_and_interleave(simd, [c0], scale, out);
            }
        }
        2 => {
            for ((out, c0), c1) in out
                .as_chunks_mut::<32>()
                .0
                .iter_mut()
                .zip(plane(0))
                .zip(plane(1))
            {
                math::round_and_interleave(simd, [c0, c1], scale, out);
            }
        }
        3 => {
            for (((out, c0), c1), c2) in out
                .as_chunks_mut::<48>()
                .0
                .iter_mut()
                .zip(plane(0))
                .zip(plane(1))
                .zip(plane(2))
            {
                math::round_and_interleave(simd, [c0, c1, c2], scale, out);
            }
        }
        4 => {
            for ((((out, c0), c1), c2), c3) in out
                .as_chunks_mut::<64>()
                .0
                .iter_mut()
                .zip(plane(0))
                .zip(plane(1))
                .zip(plane(2))
                .zip(plane(3))
            {
                math::round_and_interleave(simd, [c0, c1, c2, c3], scale, out);
            }
        }
        _ => unreachable!(),
    }

    for (i, pixel) in tail.as_chunks_mut::<N>().0.iter_mut().enumerate() {
        for (value, plane) in pixel.iter_mut().zip(planes) {
            *value = math::round_to_u8(plane[blocks + i] * scale);
        }
    }
}

fn convert_color_space(image: &mut DecodedImage<'_>, bit_depth: u8) -> Result<()> {
    let cancel = image.cancel;

    if let Some(jp2::colr::ColorSpace::Enumerated(e)) = &image
        .boxes
        .color_specification
        .as_ref()
        .map(|i| &i.color_space)
    {
        match e {
            EnumeratedColorspace::Sycc => {
                dispatch!(Level::new(), simd => {
                    sycc_to_rgb(simd, image.decoded_components, bit_depth, cancel)
                })?;
            }
            EnumeratedColorspace::CieLab(cielab) => {
                dispatch!(Level::new(), simd => {
                    cielab_to_rgb(simd, image.decoded_components, bit_depth, cielab, cancel)
                })?;
            }
            EnumeratedColorspace::Ycck => {
                dispatch!(Level::new(), simd => {
                    ycck_to_cmyk(simd, image.decoded_components, bit_depth, cancel)
                })?;
            }
            _ => {}
        }
    }

    Ok(())
}

fn get_color_space(boxes: &ImageBoxes, num_components: usize) -> Result<ColorSpace> {
    let cs = match boxes
        .color_specification
        .as_ref()
        .map(|c| &c.color_space)
        .unwrap_or(&jp2::colr::ColorSpace::Unknown)
    {
        jp2::colr::ColorSpace::Enumerated(e) => match e {
            EnumeratedColorspace::Cmyk | EnumeratedColorspace::Ycck => ColorSpace::CMYK,
            EnumeratedColorspace::Srgb => ColorSpace::RGB,
            EnumeratedColorspace::RommRgb => ColorSpace::Icc {
                profile: include_bytes!("../assets/ProPhoto-v2-micro.icc").to_vec(),
                num_channels: 3,
            },
            EnumeratedColorspace::EsRgb => ColorSpace::RGB,
            EnumeratedColorspace::Greyscale => ColorSpace::Gray,
            EnumeratedColorspace::Sycc => ColorSpace::RGB,
            EnumeratedColorspace::CieLab(_) => ColorSpace::Icc {
                profile: include_bytes!("../assets/LAB.icc").to_vec(),
                num_channels: 3,
            },
            _ => bail!(FormatError::Unsupported),
        },
        jp2::colr::ColorSpace::Icc(icc) => {
            if let Some(metadata) = ICCMetadata::from_data(icc) {
                ColorSpace::Icc {
                    profile: icc.clone(),
                    num_channels: metadata.color_space.num_components(),
                }
            } else {
                // Fall back to RGB for unparseable profiles (OpenJPEG test orb-blue10-lin-jp2).
                ColorSpace::RGB
            }
        }
        jp2::colr::ColorSpace::Unknown => match num_components {
            1 => ColorSpace::Gray,
            3 => ColorSpace::RGB,
            4 => ColorSpace::CMYK,
            _ => ColorSpace::Unknown {
                num_channels: u8::try_from(num_components)
                    .map_err(|_| ValidationError::TooManyChannels)?,
            },
        },
    };

    Ok(cs)
}

fn resolve_palette_indices(
    components: Vec<ComponentData>,
    boxes: &ImageBoxes,
    cancel: Cancel<'_>,
) -> Result<Vec<ComponentData>> {
    let Some(palette) = boxes.palette.as_ref() else {
        return Ok(components);
    };

    let mapping = boxes.component_mapping.as_ref().unwrap();
    let max_index = palette.entries.len() as i64 - 1;
    let mut resolved = Vec::with_capacity(mapping.entries.len());

    for entry in &mapping.entries {
        cancel.check()?;

        let component_idx = entry.component_index as usize;
        let component = components
            .get(component_idx)
            .ok_or(ColorError::PaletteResolutionFailed)?;

        match entry.mapping_type {
            ComponentMappingType::Direct => resolved.push(component.clone()),
            ComponentMappingType::Palette { column } => {
                let column_idx = column as usize;
                let column_info = palette
                    .columns
                    .get(column_idx)
                    .ok_or(ColorError::PaletteResolutionFailed)?;

                let capacity = component
                    .container
                    .truncated()
                    .len()
                    .checked_add(SIMD_WIDTH)
                    .ok_or(ValidationError::ImageTooLarge)?;
                let mut mapped = Vec::new();
                mapped
                    .try_reserve_exact(capacity)
                    .map_err(|_| ValidationError::ImageTooLarge)?;

                for (i, &sample) in component.container.truncated().iter().enumerate() {
                    if i % CHUNK == 0 {
                        cancel.check()?;
                    }

                    // Lossy decoding can reconstruct indices outside the palette.
                    let index = ((sample + 0.5) as i64).clamp(0, max_index);
                    let value = palette
                        .map(index as usize, column_idx)
                        .ok_or(ColorError::PaletteResolutionFailed)?;
                    mapped.push(value as f32);
                }

                resolved.push(ComponentData {
                    container: math::SimdBuffer::try_new(mapped)?,
                    bit_depth: column_info.bit_depth,
                });
            }
        }
    }

    Ok(resolved)
}

#[inline(always)]
fn cielab_to_rgb<S: Simd>(
    simd: S,
    components: &mut [ComponentData],
    bit_depth: u8,
    lab: &CieLab,
    cancel: Cancel<'_>,
) -> Result<()> {
    let (head, _) = components
        .split_at_mut_checked(3)
        .ok_or(ColorError::LabConversionFailed)?;

    let [l, a, b] = head else {
        unreachable!();
    };

    let prec0 = l.bit_depth;
    let prec1 = a.bit_depth;
    let prec2 = b.bit_depth;

    // Prevent underflows/divisions by zero further below.
    if prec0 < 4 || prec1 < 4 || prec2 < 4 {
        bail!(ColorError::LabConversionFailed);
    }

    let rl = lab.rl.unwrap_or(100);
    let ra = lab.ra.unwrap_or(170);
    let rb = lab.rb.unwrap_or(200);
    let ol = lab.ol.unwrap_or(0);
    let oa = lab.oa.unwrap_or(1 << (bit_depth - 1));
    let ob = lab
        .ob
        .unwrap_or((1 << (bit_depth - 2)) + (1 << (bit_depth - 3)));

    // Copied from OpenJPEG.
    let min_l = -(rl as f32 * ol as f32) / ((1 << prec0) - 1) as f32;
    let max_l = min_l + rl as f32;
    let min_a = -(ra as f32 * oa as f32) / ((1 << prec1) - 1) as f32;
    let max_a = min_a + ra as f32;
    let min_b = -(rb as f32 * ob as f32) / ((1 << prec2) - 1) as f32;
    let max_b = min_b + rb as f32;

    let bit_max = (1_u32 << bit_depth) - 1;

    let divisor_l = ((1 << prec0) - 1) as f32;
    let divisor_a = ((1 << prec1) - 1) as f32;
    let divisor_b = ((1 << prec2) - 1) as f32;

    let scale_l_final = bit_max as f32 / 100.0;
    let scale_ab_final = bit_max as f32 / 255.0;

    let l_offset = min_l * scale_l_final;
    let l_scale = (max_l - min_l) / divisor_l * scale_l_final;
    let a_offset = (min_a + 128.0) * scale_ab_final;
    let a_scale = (max_a - min_a) / divisor_a * scale_ab_final;
    let b_offset = (min_b + 128.0) * scale_ab_final;
    let b_scale = (max_b - min_b) / divisor_b * scale_ab_final;

    let l_offset_v = f32x8::splat(simd, l_offset);
    let l_scale_v = f32x8::splat(simd, l_scale);
    let a_offset_v = f32x8::splat(simd, a_offset);
    let a_scale_v = f32x8::splat(simd, a_scale);
    let b_offset_v = f32x8::splat(simd, b_offset);
    let b_scale_v = f32x8::splat(simd, b_scale);

    // Only normalizes the Lab values; the color conversion happens through the Lab ICC profile.
    for (i, ((l_chunk, a_chunk), b_chunk)) in l
        .container
        .as_chunks_mut::<SIMD_WIDTH>()
        .0
        .iter_mut()
        .zip(a.container.as_chunks_mut::<SIMD_WIDTH>().0)
        .zip(b.container.as_chunks_mut::<SIMD_WIDTH>().0)
        .enumerate()
    {
        if i % (CHUNK / SIMD_WIDTH) == 0 {
            cancel.check()?;
        }

        let l_v = f32x8::from_slice(simd, l_chunk);
        let a_v = f32x8::from_slice(simd, a_chunk);
        let b_v = f32x8::from_slice(simd, b_chunk);

        l_v.mul_add(l_scale_v, l_offset_v).store(l_chunk);
        a_v.mul_add(a_scale_v, a_offset_v).store(a_chunk);
        b_v.mul_add(b_scale_v, b_offset_v).store(b_chunk);
    }

    Ok(())
}

#[inline(always)]
fn ycck_to_cmyk<S: Simd>(
    simd: S,
    components: &mut [ComponentData],
    bit_depth: u8,
    cancel: Cancel<'_>,
) -> Result<()> {
    sycc_to_rgb_inner::<S, true>(simd, components, bit_depth, cancel)
}

#[inline(always)]
fn sycc_to_rgb<S: Simd>(
    simd: S,
    components: &mut [ComponentData],
    bit_depth: u8,
    cancel: Cancel<'_>,
) -> Result<()> {
    sycc_to_rgb_inner::<S, false>(simd, components, bit_depth, cancel)
}

#[inline(always)]
fn sycc_to_rgb_inner<S: Simd, const INVERT: bool>(
    simd: S,
    components: &mut [ComponentData],
    bit_depth: u8,
    cancel: Cancel<'_>,
) -> Result<()> {
    let offset = (1_u32 << (bit_depth as u32 - 1)) as f32;
    let max_value = ((1_u32 << bit_depth as u32) - 1) as f32;

    let (head, _) = components
        .split_at_mut_checked(3)
        .ok_or(ColorError::SyccConversionFailed)?;

    let [y, cb, cr] = head else {
        unreachable!();
    };

    let offset_v = f32x8::splat(simd, offset);
    let max_v = f32x8::splat(simd, max_value);
    let zero_v = f32x8::splat(simd, 0.0);
    let cr_to_r = f32x8::splat(simd, 1.402);
    let cb_to_g = f32x8::splat(simd, -0.344136);
    let cr_to_g = f32x8::splat(simd, -0.714136);
    let cb_to_b = f32x8::splat(simd, 1.772);

    for (i, ((y_chunk, cb_chunk), cr_chunk)) in y
        .container
        .as_chunks_mut::<SIMD_WIDTH>()
        .0
        .iter_mut()
        .zip(cb.container.as_chunks_mut::<SIMD_WIDTH>().0)
        .zip(cr.container.as_chunks_mut::<SIMD_WIDTH>().0)
        .enumerate()
    {
        if i % (CHUNK / SIMD_WIDTH) == 0 {
            cancel.check()?;
        }

        let y_v = f32x8::from_slice(simd, y_chunk);
        let cb_v = f32x8::from_slice(simd, cb_chunk) - offset_v;
        let cr_v = f32x8::from_slice(simd, cr_chunk) - offset_v;

        let r = cr_v.mul_add(cr_to_r, y_v).min(max_v).max(zero_v);
        let g = cr_v
            .mul_add(cr_to_g, cb_v.mul_add(cb_to_g, y_v))
            .min(max_v)
            .max(zero_v);
        let b = cb_v.mul_add(cb_to_b, y_v).min(max_v).max(zero_v);

        if INVERT {
            (max_v - r).store(y_chunk);
            (max_v - g).store(cb_chunk);
            (max_v - b).store(cr_chunk);
        } else {
            r.store(y_chunk);
            g.store(cb_chunk);
            b.store(cr_chunk);
        }
    }

    Ok(())
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use std::path::Path;

    fn extract_jp2_from_pdf(pdf: &[u8]) -> &[u8] {
        let start = pdf
            .windows(JP2_MAGIC.len())
            .position(|w| w == JP2_MAGIC)
            .expect("JP2 magic in fixture PDF");
        let marker = b"\nendstream";
        let end = pdf[start..]
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("endstream marker")
            + start;
        &pdf[start..end]
    }

    fn parse_ppm_p6(ppm: &[u8]) -> (u32, u32, &[u8]) {
        let mut spaces = ppm
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_ascii_whitespace());
        let p6_end = spaces.next().unwrap().0;
        assert_eq!(&ppm[..p6_end], b"P6");
        let w_end = spaces.next().unwrap().0;
        let h_end = spaces.next().unwrap().0;
        let max_end = spaces.next().unwrap().0;
        let w: u32 = core::str::from_utf8(&ppm[p6_end + 1..w_end])
            .unwrap()
            .parse()
            .unwrap();
        let h: u32 = core::str::from_utf8(&ppm[w_end + 1..h_end])
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(&ppm[h_end + 1..max_end], b"255");
        (w, h, &ppm[max_end + 1..])
    }

    #[test]
    fn scan_raster_jpx_fixtures_fused_simd_and_reused_context_match_reference() {
        let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pdf-page-ops/tests/fixtures/scan-raster-jpx");
        if !fixture_dir.exists() {
            return;
        }

        let cases: &[(&str, u8)] = &[
            ("gray", 1),
            ("gray1", 1),
            ("gray16", 1),
            ("gray-signed", 1),
            ("gray-alpha", 1),
            ("rgb", 3),
            ("rgb16", 3),
            ("rgb-alpha", 3),
            ("sycc444", 3),
        ];

        let loaded: Vec<(&str, u8, Vec<u8>, Vec<u8>)> = cases
            .iter()
            .map(|&(name, expected_comps)| {
                let pdf = std::fs::read(fixture_dir.join(format!("{name}.pdf"))).unwrap();
                let ppm = std::fs::read(fixture_dir.join(format!("{name}-expected.ppm"))).unwrap();
                (name, expected_comps, pdf, ppm)
            })
            .collect();

        let images: Vec<Image<'_>> = loaded
            .iter()
            .map(|(_, _, pdf, _)| {
                let jp2 = extract_jp2_from_pdf(pdf);
                Image::new(jp2, &DecodeSettings::default()).unwrap()
            })
            .collect();

        fn scalar_poppler_byte(v: f32, prec: u8, sgnd: bool, irreversible: bool) -> u8 {
            let mut val: i32 = if irreversible {
                if v > i32::MAX as f32 {
                    i32::MAX
                } else if v < i32::MIN as f32 {
                    i32::MIN
                } else {
                    v.round_ties_even() as i32
                }
            } else {
                v as i32
            };
            let (min_c, max_c, dc) = if sgnd {
                (-(1_i32 << (prec - 1)), (1_i32 << (prec - 1)) - 1, 0_i32)
            } else {
                (0_i32, ((1_u32 << prec) - 1) as i32, 1_i32 << (prec - 1))
            };
            val = val.saturating_add(dc).clamp(min_c, max_c);
            if sgnd {
                val += 128;
            }
            if prec == 16 {
                val = (val + 128) >> 8;
            } else if prec == 1 {
                val *= 128;
            }
            val.clamp(0, 255) as u8
        }

        let mut reused_ctx = DecoderContext::default();
        for ((name, expected_comps, _, ppm), image) in loaded.iter().zip(&images) {
            let (w, h, _) = parse_ppm_p6(ppm);
            let decoded = image
                .decode_poppler_8bit(w, h, *expected_comps)
                .unwrap()
                .expect("fixture should use decode_poppler_8bit fast path");

            // Reference: unfused decode_raw (defer_mct = false) + scalar_poppler_byte.
            let mut ref_ctx = DecoderContext::default();
            j2c::decode_raw(
                image.codestream,
                &image.header,
                &mut ref_ctx,
                Cancel(None),
                false,
                None,
                false,
            )
            .unwrap();
            let n = (w * h) as usize;
            let comps = usize::from(*expected_comps);
            let mut expected = vec![0_u8; n * comps];
            for c in 0..comps {
                let info = &image.header.component_infos[c];
                let prec = info.size_info.precision;
                let sgnd = info.size_info.is_signed;
                let irrev = info.wavelet_transform() == j2c::WaveletTransform::Irreversible97;
                let samples = ref_ctx.channel_data[c].samples();
                for (i, &v) in samples[..n].iter().enumerate() {
                    expected[i * comps + c] = scalar_poppler_byte(v, prec, sgnd, irrev);
                }
            }
            assert_eq!(
                decoded, expected,
                "decode_poppler_8bit fused/SIMD mismatch vs unfused scalar for scan-raster-jpx/{name}"
            );

            // Also verify Image::decode with a reused DecoderContext matches a fresh DecoderContext.
            let mut fresh_ctx = DecoderContext::default();
            let via_reused = image.decode(&mut reused_ctx).unwrap().data_u8().unwrap();
            let via_fresh = image.decode(&mut fresh_ctx).unwrap().data_u8().unwrap();
            assert_eq!(
                via_reused, via_fresh,
                "reused DecoderContext mismatch for scan-raster-jpx/{name}"
            );
        }
    }

    fn minimal_j2c_with_options(
        width: u32,
        height: u32,
        tile_w: u32,
        tile_h: u32,
        components: u16,
        decomp_levels: u8,
        precinct_byte: Option<u8>,
        packet_payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        // SOC
        out.extend_from_slice(&[0xFF, 0x4F]);
        // SIZ
        let lsiz = 38_u16 + components * 3;
        out.extend_from_slice(&[0xFF, 0x51]);
        out.extend_from_slice(&lsiz.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes()); // Rsiz
        out.extend_from_slice(&width.to_be_bytes()); // Xsiz
        out.extend_from_slice(&height.to_be_bytes()); // Ysiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // XOsiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // YOsiz
        out.extend_from_slice(&tile_w.to_be_bytes()); // XTsiz
        out.extend_from_slice(&tile_h.to_be_bytes()); // YTsiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // XTOsiz
        out.extend_from_slice(&0_u32.to_be_bytes()); // YTOsiz
        out.extend_from_slice(&components.to_be_bytes()); // Csiz
        for _ in 0..components {
            out.extend_from_slice(&[7, 1, 1]); // 8-bit unsigned, 1x1 subsampling
        }
        // COD
        let num_res = usize::from(decomp_levels) + 1;
        let scod = if precinct_byte.is_some() { 1_u8 } else { 0_u8 };
        let lcod = 12_u16
            + if precinct_byte.is_some() {
                num_res as u16
            } else {
                0
            };
        out.extend_from_slice(&[0xFF, 0x52]);
        out.extend_from_slice(&lcod.to_be_bytes());
        out.extend_from_slice(&[
            scod,
            0, // LRCP
            0,
            1, // 1 layer
            0, // no MCT
            decomp_levels,
            4,
            4,
            0,
            1, // 5-3 reversible
        ]);
        if let Some(p) = precinct_byte {
            for _ in 0..num_res {
                out.push(p);
            }
        }
        // QCD (no quantization: 1 LL + 3 * decomp_levels subbands)
        let num_subbands = 1 + 3 * usize::from(decomp_levels);
        let lqcd = 3_u16 + num_subbands as u16;
        out.extend_from_slice(&[0xFF, 0x5C]);
        out.extend_from_slice(&lqcd.to_be_bytes());
        out.push(0x40);
        for _ in 0..num_subbands {
            out.push(0x40);
        }
        // SOT + SOD + packet payload + EOC
        let psot = 14_u32 + packet_payload.len() as u32;
        out.extend_from_slice(&[0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00]);
        out.extend_from_slice(&psot.to_be_bytes());
        out.extend_from_slice(&[0x00, 0x01, 0xFF, 0x93]);
        out.extend_from_slice(packet_payload);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn accepts_healthy_large_scans_and_reduced_resolution_maps() {
        // 8000 x 8000 x 3 RGB (192M samples) and A3 600 DPI 7016 x 9933 x 3 (209M samples)
        // must pass header validation.
        for (w, h) in [(8_000, 8_000), (7_016, 9_933)] {
            let j2c = minimal_j2c_with_options(w, h, w, h, 3, 0, None, &[0, 0, 0]);
            let img = Image::new(&j2c, &DecodeSettings::default())
                .unwrap_or_else(|e| panic!("healthy {w}x{h} RGB rejected: {e}"));
            assert_eq!((img.width(), img.height()), (w, h));
        }

        // A >80 MP map (12000 x 12000 = 144 MP) decoded at a reduced resolution level
        // needs only 1500 x 1500 pixels and must pass both validation and decoding.
        let empty_packets = vec![0_u8; 4 * 3]; // 4 resolutions * 3 components (1 precinct each)
        let map_j2c =
            minimal_j2c_with_options(12_000, 12_000, 12_000, 12_000, 3, 3, None, &empty_packets);
        let settings = DecodeSettings {
            target_resolution: Some((1_500, 1_500)),
            ..DecodeSettings::default()
        };
        let img = Image::new(&map_j2c, &settings)
            .expect("reduced-resolution >80 MP map must pass header validation")
            .with_max_pixels(16_000_000);
        assert_eq!((img.width(), img.height()), (1_500, 1_500));
        let mut ctx = DecoderContext::default();
        let decoded = img
            .decode(&mut ctx)
            .expect("reduced-resolution map should decode");
        assert_eq!(decoded.components().len(), 3);
        assert_eq!(decoded.components()[0].samples().len(), 1_500 * 1_500);
    }

    #[test]
    fn rejects_invalid_tile_counts_unbacked_streams_and_caller_budget_excess() {
        // 1) Exceeds ISO/IEC 15444-1 16-bit Isot limit (> 65,535 tiles), including the 81-byte case.
        for codestream in [
            minimal_j2c_with_options(128, 8_388_736, 128, 128, 1, 0, None, &[]),
            minimal_j2c_with_options(1, 65_536, 1, 1, 1, 0, None, &[]),
        ] {
            let err = Image::new(&codestream, &DecodeSettings::default())
                .err()
                .expect("tile count > 65535 must fail header parse");
            assert_eq!(err, DecodeError::Validation(ValidationError::ImageTooLarge));
        }

        // 2) Within 65,535 tiles, but the stream cannot physically hold the declared tiles
        //    (65,535 tiles * 12B SOT > 16 remaining bytes) or precincts (257 precincts > 0 bytes,
        //    or 1x1 precinct bomb on 4096x4096 > 1 byte).
        let unbacked_cases = [
            minimal_j2c_with_options(128, 8_388_480, 128, 128, 1, 0, None, &[]),
            minimal_j2c_with_options(128, 8_388_736, 128, 8_388_736, 1, 0, None, &[]),
            minimal_j2c_with_options(4_096, 4_096, 4_096, 4_096, 1, 0, Some(0x00), &[0]),
        ];
        for (idx, codestream) in unbacked_cases.iter().enumerate() {
            let img = Image::new(codestream, &DecodeSettings::default())
                .unwrap_or_else(|e| panic!("unbacked case {idx} should parse header first: {e}"));
            let mut ctx = DecoderContext::default();
            let err = img
                .decode(&mut ctx)
                .err()
                .unwrap_or_else(|| panic!("unbacked case {idx} must fail before allocating"));
            assert_eq!(
                err,
                DecodeError::Validation(ValidationError::ImageTooLarge),
                "unbacked case {idx} returned unexpected error"
            );
        }

        // 3) Caller budget rejects a valid header before allocating frame buffers.
        let big_rgb = minimal_j2c_with_options(8_000, 8_000, 8_000, 8_000, 3, 0, None, &[0, 0, 0]);
        let img = Image::new(&big_rgb, &DecodeSettings::default())
            .unwrap()
            .with_max_pixels(16_000_000);
        let mut ctx = DecoderContext::default();
        assert_eq!(
            img.decode(&mut ctx).err(),
            Some(DecodeError::Validation(ValidationError::ImageTooLarge))
        );
    }
}
