//! Bounded per-page decoded image cache, pre-decoded Flate handoff, and
//! compact 1-bit bilevel decoding for `evb-pdf-tile`.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use hayro::hayro_interpret::{CacheKey, ImageData, LumaData, RasterImage};
use hayro::hayro_syntax::object::dict::keys::*;
use hayro::hayro_syntax::object::stream::ImageDecodeParams;
use hayro::hayro_syntax::object::{Dict, Name, Object, Stream};
use hayro::hayro_syntax::Filter;

/// Maximum retained bytes for decoded images in one `SinglePageSlice` (64 MiB).
pub(crate) const MAX_IMAGE_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum retained bytes for Flate streams pre-inflated during `OP_OPEN` (48 MiB).
pub(crate) const MAX_PREDECODED_FLATE_BYTES: usize = 48 * 1024 * 1024;

/// Fast non-cryptographic hasher for internal integer/key caches.
#[derive(Default)]
pub(crate) struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(5) ^ u64::from(b);
            self.0 = self.0.wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

pub(crate) type FastHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// Page-level resource flags collected once during `OP_OPEN` validation.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PageImageMetadata {
    pub has_transfer_functions: bool,
    pub has_form_color_spaces: bool,
    pub has_default_gray: bool,
    pub has_default_rgb: bool,
}

impl PageImageMetadata {
    #[inline]
    pub(crate) fn safe_for_direct_gray(&self) -> bool {
        !self.has_transfer_functions && !self.has_form_color_spaces && !self.has_default_gray
    }

    #[inline]
    pub(crate) fn safe_for_direct_rgb(&self) -> bool {
        !self.has_transfer_functions && !self.has_form_color_spaces && !self.has_default_rgb
    }

    #[inline]
    pub(crate) fn context_independent(&self) -> bool {
        !self.has_transfer_functions && !self.has_form_color_spaces
    }
}

/// Flate-decoded image bytes validated during `OP_OPEN` and handed directly to the
/// renderer cache so `OP_RENDER` does not inflate the stream a second time.
pub(crate) struct PredecodedFlate {
    pub cache_key: u128,
    pub data: Vec<u8>,
    pub predictor: u32,
    pub colors: usize,
    pub bits_per_component: usize,
    pub columns: usize,
}

struct DecodedPacked1Bit {
    data: Vec<u8>,
    width: u32,
    height: u32,
    scale_factors: (f32, f32),
}

/// Optional alpha channel stored alongside a cached `Luma8` or `Rgb8` image.
pub(crate) struct CachedAlpha {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub interpolate: bool,
}

/// Compact decoded image payload (never expanded to 4 Bpp RGBA8 in the cache).
pub(crate) enum CachedImageData {
    /// Packed 1-bit MSB-first bitmap (`ceil(width / 8) * height` bytes).
    /// `lut2` maps bit `0` and bit `1` to 8-bit luma (raster) or 8-bit alpha (stencil).
    Packed1Bit {
        data: Vec<u8>,
        width: u32,
        height: u32,
        row_bytes: usize,
        lut2: [u8; 2],
        interpolate: bool,
        scale_factors: (f32, f32),
    },
    /// Compact 1-channel 8-bit luma image (or 8-bit stencil alpha mask).
    Luma8 {
        data: Vec<u8>,
        width: u32,
        height: u32,
        interpolate: bool,
        scale_factors: (f32, f32),
        alpha: Option<CachedAlpha>,
    },
    /// Compact 3-channel 8-bit RGB image.
    Rgb8 {
        data: Vec<u8>,
        width: u32,
        height: u32,
        interpolate: bool,
        scale_factors: (f32, f32),
        alpha: Option<CachedAlpha>,
    },
}

impl CachedImageData {
    pub(crate) fn byte_len(&self) -> usize {
        match self {
            Self::Packed1Bit { data, .. } => data.len(),
            Self::Luma8 { data, alpha, .. } | Self::Rgb8 { data, alpha, .. } => {
                data.len() + alpha.as_ref().map_or(0, |a| a.data.len())
            }
        }
    }

    pub(crate) fn width(&self) -> u32 {
        match self {
            Self::Packed1Bit { width, .. }
            | Self::Luma8 { width, .. }
            | Self::Rgb8 { width, .. } => *width,
        }
    }

    pub(crate) fn height(&self) -> u32 {
        match self {
            Self::Packed1Bit { height, .. }
            | Self::Luma8 { height, .. }
            | Self::Rgb8 { height, .. } => *height,
        }
    }

    pub(crate) fn interpolate(&self) -> bool {
        match self {
            Self::Packed1Bit { interpolate, .. }
            | Self::Luma8 { interpolate, .. }
            | Self::Rgb8 { interpolate, .. } => *interpolate,
        }
    }

    pub(crate) fn scale_factors(&self) -> (f32, f32) {
        match self {
            Self::Packed1Bit { scale_factors, .. }
            | Self::Luma8 { scale_factors, .. }
            | Self::Rgb8 { scale_factors, .. } => *scale_factors,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ImageCacheKey {
    stream_key: u128,
    is_stencil: bool,
    /// Only populated for JPX streams where `target_dimension` affects wavelet resolution.
    jpx_target: Option<(u32, u32)>,
    /// Only populated when the page uses transfer functions or nested form color spaces.
    draw_ordinal: Option<u32>,
}

struct CacheEntry {
    data: Rc<CachedImageData>,
    bytes: usize,
    last_used: u64,
}

/// Bounded LRU image cache scoped to a single `SinglePageSlice`.
pub(crate) struct ImageCache {
    entries: FastHashMap<ImageCacheKey, CacheEntry>,
    predecoded_flate: FastHashMap<u128, PredecodedFlate>,
    cached_bytes: usize,
    predecoded_bytes: usize,
    max_bytes: usize,
    seq: u64,
    #[cfg(test)]
    decode_misses: usize,
    #[cfg(test)]
    predecoded_hits: usize,
}

impl ImageCache {
    pub(crate) fn new(predecoded: Vec<PredecodedFlate>) -> Self {
        Self::with_budget(predecoded, MAX_IMAGE_CACHE_BYTES)
    }

    pub(crate) fn with_budget(predecoded: Vec<PredecodedFlate>, max_bytes: usize) -> Self {
        let mut predecoded_flate = FastHashMap::default();
        let mut predecoded_bytes = 0usize;
        for item in predecoded {
            let len = item.data.len();
            if predecoded_bytes.saturating_add(len) <= max_bytes {
                if let Some(prev) = predecoded_flate.insert(item.cache_key, item) {
                    predecoded_bytes = predecoded_bytes.saturating_sub(prev.data.len());
                }
                predecoded_bytes += len;
            }
        }
        Self {
            entries: FastHashMap::default(),
            predecoded_flate,
            cached_bytes: 0,
            predecoded_bytes,
            max_bytes,
            seq: 0,
            #[cfg(test)]
            decode_misses: 0,
            #[cfg(test)]
            predecoded_hits: 0,
        }
    }

    fn take_predecoded(&mut self, stream_key: u128) -> Option<PredecodedFlate> {
        let item = self.predecoded_flate.remove(&stream_key)?;
        self.predecoded_bytes = self.predecoded_bytes.saturating_sub(item.data.len());
        #[cfg(test)]
        {
            self.predecoded_hits += 1;
        }
        Some(item)
    }

    fn get(&mut self, key: ImageCacheKey) -> Option<Rc<CachedImageData>> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = seq;
        Some(Rc::clone(&entry.data))
    }

    fn insert_or_return(
        &mut self,
        key: ImageCacheKey,
        data: CachedImageData,
    ) -> Rc<CachedImageData> {
        let bytes = data.byte_len();
        let rc = Rc::new(data);
        if bytes > self.max_bytes {
            return rc;
        }

        if let Some(old) = self.entries.remove(&key) {
            self.cached_bytes = self.cached_bytes.saturating_sub(old.bytes);
        }

        // Evict LRU entries until `cached_bytes + predecoded_bytes + bytes <= max_bytes`.
        while self.cached_bytes + self.predecoded_bytes + bytes > self.max_bytes {
            if let Some((&evict_key, _)) =
                self.entries.iter().min_by_key(|(_, entry)| entry.last_used)
            {
                if let Some(removed) = self.entries.remove(&evict_key) {
                    self.cached_bytes = self.cached_bytes.saturating_sub(removed.bytes);
                }
            } else if let Some(&evict_flate_key) = self.predecoded_flate.keys().next() {
                if let Some(removed) = self.predecoded_flate.remove(&evict_flate_key) {
                    self.predecoded_bytes =
                        self.predecoded_bytes.saturating_sub(removed.data.len());
                }
            } else {
                break;
            }
        }

        if self.cached_bytes + self.predecoded_bytes + bytes <= self.max_bytes {
            self.seq = self.seq.wrapping_add(1);
            self.entries.insert(
                key,
                CacheEntry {
                    data: Rc::clone(&rc),
                    bytes,
                    last_used: self.seq,
                },
            );
            self.cached_bytes += bytes;
        }

        rc
    }

    /// Resolve (or decode + cache) a raster image.
    pub(crate) fn get_or_decode_raster(
        &mut self,
        raster: &RasterImage<'_>,
        target_dim: Option<(u32, u32)>,
        meta: &PageImageMetadata,
        draw_ordinal: Option<u32>,
    ) -> Option<Rc<CachedImageData>> {
        let stream = raster.stream();
        let stream_key = raster.cache_key();
        let filters = stream.filters();
        let is_jpx = filters.contains(&Filter::JpxDecode);
        let cacheable = meta.context_independent() || draw_ordinal.is_some();

        let key = ImageCacheKey {
            stream_key,
            is_stencil: false,
            jpx_target: if is_jpx { target_dim } else { None },
            draw_ordinal: if meta.context_independent() {
                None
            } else {
                draw_ordinal
            },
        };

        if cacheable {
            if let Some(hit) = self.get(key) {
                return Some(hit);
            }
        }

        #[cfg(test)]
        {
            self.decode_misses += 1;
        }

        let decoded = self
            .try_decode_packed_1bit_raster(
                stream,
                stream_key,
                raster.width(),
                raster.height(),
                &filters,
                meta,
            )
            .or_else(|| {
                self.try_consume_predecoded_flate_8bit(
                    stream,
                    stream_key,
                    raster.width(),
                    raster.height(),
                    meta,
                )
            })
            .or_else(|| decode_raster_via_hayro(raster, target_dim))?;

        if cacheable {
            Some(self.insert_or_return(key, decoded))
        } else {
            Some(Rc::new(decoded))
        }
    }

    /// Fast path: decode a 1-bit `DeviceGray` raster image directly into packed 1-bit bytes
    /// (4.35 MiB for 35 MP instead of 35 MiB Luma8 / 140 MiB RGBA8).
    fn try_decode_packed_1bit_raster(
        &mut self,
        stream: &Stream<'_>,
        stream_key: u128,
        img_w: u32,
        img_h: u32,
        filters: &[Filter],
        meta: &PageImageMetadata,
    ) -> Option<CachedImageData> {
        if !meta.safe_for_direct_gray() || img_w == 0 || img_h == 0 {
            return None;
        }
        if filters
            .iter()
            .any(|f| matches!(f, Filter::DctDecode | Filter::JpxDecode))
        {
            return None;
        }

        let dict = stream.dict();
        if dict.contains_key(SMASK) || dict.contains_key(MASK) || dict.contains_key(SMASK_IN_DATA) {
            return None;
        }

        let cs_name = single_cs_name(dict)?;
        if !matches!(cs_name.as_ref(), b"DeviceGray" | b"G") {
            return None;
        }

        let bpc = dict
            .get::<u8>(BPC)
            .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT))?;
        if bpc != 1 {
            return None;
        }

        let (d0, d1) = parse_1bit_decode_pair(dict)?;
        let lut2 = [
            (d0.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (d1.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        ];
        let interpolate = dict
            .get::<bool>(I)
            .or_else(|| dict.get::<bool>(INTERPOLATE))
            .unwrap_or(false);

        let is_ccitt = filters.contains(&Filter::CcittFaxDecode);
        let decoded = self.decode_packed_1bit_bytes(stream, stream_key, img_w, img_h, is_ccitt)?;
        let row_bytes = (decoded.width as usize).div_ceil(8);

        Some(CachedImageData::Packed1Bit {
            data: decoded.data,
            width: decoded.width,
            height: decoded.height,
            row_bytes,
            lut2,
            interpolate,
            scale_factors: decoded.scale_factors,
        })
    }

    fn decode_packed_1bit_bytes(
        &mut self,
        stream: &Stream<'_>,
        stream_key: u128,
        img_w: u32,
        img_h: u32,
        is_ccitt: bool,
    ) -> Option<DecodedPacked1Bit> {
        if let Some(pre) = self.take_predecoded(stream_key) {
            let mut data = apply_predictor_in_place(
                pre.data,
                pre.predictor,
                pre.colors,
                pre.bits_per_component,
                pre.columns,
            )?;
            let row_bytes = (img_w as usize).div_ceil(8);
            let expected = row_bytes.checked_mul(img_h as usize)?;
            if data.len() > expected {
                data.truncate(expected);
            } else if data.len() < expected {
                data.resize(expected, 0);
            }
            return Some(DecodedPacked1Bit {
                data,
                width: img_w,
                height: img_h,
                scale_factors: (1.0, 1.0),
            });
        }

        let decode_params = ImageDecodeParams {
            is_indexed: true,
            bpc: Some(1),
            num_components: Some(1),
            target_dimension: None,
            width: img_w,
            height: img_h,
        };
        let decoded = stream.decoded_image(&decode_params).ok()?;
        if let Some(meta) = &decoded.image_data {
            if meta.bits_per_component != 1 {
                return None;
            }
        }

        let (scale_x, scale_y, decoded_w, decoded_h) = match &decoded.image_data {
            Some(d) if d.width > 0 && d.height > 0 => (
                img_w as f32 / d.width as f32,
                img_h as f32 / d.height as f32,
                d.width,
                d.height,
            ),
            _ => (1.0, 1.0, img_w, img_h),
        };

        let row_bytes = (decoded_w as usize).div_ceil(8);
        let expected = row_bytes.checked_mul(decoded_h as usize)?;
        let mut data = decoded.data.into_owned();

        if is_ccitt && data.len() < expected {
            // Rare truncated / early-EOB CCITT stream: let hayro handle exact row-truncation rules.
            return None;
        }
        if data.len() > expected {
            data.truncate(expected);
        } else if data.len() < expected {
            data.resize(expected, 0);
        }

        Some(DecodedPacked1Bit {
            data,
            width: decoded_w,
            height: decoded_h,
            scale_factors: (scale_x, scale_y),
        })
    }

    /// Fast path: consume an 8-bit `DeviceGray` or `DeviceRGB` Flate stream already inflated
    /// during `OP_OPEN` validation so it is never decompressed twice.
    fn try_consume_predecoded_flate_8bit(
        &mut self,
        stream: &Stream<'_>,
        stream_key: u128,
        img_w: u32,
        img_h: u32,
        meta: &PageImageMetadata,
    ) -> Option<CachedImageData> {
        if !self.predecoded_flate.contains_key(&stream_key) || img_w == 0 || img_h == 0 {
            return None;
        }

        let dict = stream.dict();
        if dict.contains_key(SMASK) || dict.contains_key(MASK) || dict.contains_key(SMASK_IN_DATA) {
            return None;
        }

        let bpc = dict
            .get::<u8>(BPC)
            .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT))?;
        if bpc != 8 {
            return None;
        }

        let cs_name = single_cs_name(dict)?;
        let channels = match cs_name.as_ref() {
            b"DeviceGray" | b"G" if meta.safe_for_direct_gray() => 1usize,
            b"DeviceRGB" | b"RGB" if meta.safe_for_direct_rgb() => 3usize,
            _ => return None,
        };

        let invert = parse_unit_decode_invert(dict, channels)?;
        let interpolate = dict
            .get::<bool>(I)
            .or_else(|| dict.get::<bool>(INTERPOLATE))
            .unwrap_or(false);

        let pre = self.take_predecoded(stream_key)?;
        let mut data = apply_predictor_in_place(
            pre.data,
            pre.predictor,
            pre.colors,
            pre.bits_per_component,
            pre.columns,
        )?;

        let row_len = (img_w as usize).checked_mul(channels)?;
        let mut height = img_h;
        let expected = row_len.checked_mul(height as usize)?;
        if data.len() >= expected {
            data.truncate(expected);
        } else {
            height = data.len().div_ceil(row_len) as u32;
            let rem = data.len() % row_len;
            if rem != 0 {
                data.resize(data.len() + (row_len - rem), 0);
            }
        }
        if height == 0 {
            return None;
        }

        if invert {
            for b in &mut data {
                *b = 255 - *b;
            }
        }

        if channels == 1 {
            Some(CachedImageData::Luma8 {
                data,
                width: img_w,
                height,
                interpolate,
                scale_factors: (1.0, 1.0),
                alpha: None,
            })
        } else {
            Some(CachedImageData::Rgb8 {
                data,
                width: img_w,
                height,
                interpolate,
                scale_factors: (1.0, 1.0),
                alpha: None,
            })
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_bytes(&self) -> usize {
        self.cached_bytes
    }

    #[cfg(test)]
    pub(crate) fn predecoded_bytes(&self) -> usize {
        self.predecoded_bytes
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn decode_misses(&self) -> usize {
        self.decode_misses
    }

    #[cfg(test)]
    pub(crate) fn predecoded_hits(&self) -> usize {
        self.predecoded_hits
    }
}

fn decode_raster_via_hayro(
    raster: &RasterImage<'_>,
    target_dim: Option<(u32, u32)>,
) -> Option<CachedImageData> {
    let mut result = None;
    raster.with_rgba(
        |image, alpha| {
            let alpha = alpha.map(|a: LumaData| CachedAlpha {
                data: a.data,
                width: a.width,
                height: a.height,
                interpolate: a.interpolate,
            });
            result = Some(match image {
                ImageData::Luma(l) => CachedImageData::Luma8 {
                    data: l.data,
                    width: l.width,
                    height: l.height,
                    interpolate: l.interpolate,
                    scale_factors: l.scale_factors,
                    alpha,
                },
                ImageData::Rgb(r) => CachedImageData::Rgb8 {
                    data: r.data,
                    width: r.width,
                    height: r.height,
                    interpolate: r.interpolate,
                    scale_factors: r.scale_factors,
                    alpha,
                },
            });
        },
        target_dim,
    );
    result
}

fn single_cs_name<'a>(dict: &Dict<'a>) -> Option<Name<'a>> {
    match dict
        .get::<Object<'a>>(CS)
        .or_else(|| dict.get::<Object<'a>>(COLORSPACE))?
    {
        Object::Name(name) => Some(name),
        Object::Array(array) => {
            let mut iter = array.iter::<Object<'a>>();
            match (iter.next(), iter.next()) {
                (Some(Object::Name(name)), None) => Some(name),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_1bit_decode_pair(dict: &Dict<'_>) -> Option<(f32, f32)> {
    let obj = dict
        .get::<Object<'_>>(D)
        .or_else(|| dict.get::<Object<'_>>(DECODE));
    let Some(obj) = obj else {
        if dict.contains_key(D) || dict.contains_key(DECODE) {
            return None;
        }
        return Some((0.0, 1.0));
    };
    let Object::Array(array) = obj else {
        return None;
    };
    let mut iter = array.iter::<Object<'_>>();
    let (Some(Object::Number(a)), Some(Object::Number(b)), None) =
        (iter.next(), iter.next(), iter.next())
    else {
        return None;
    };
    let (a, b) = (a.as_f32(), b.as_f32());
    if !a.is_finite() || !b.is_finite() {
        return None;
    }
    Some((a, b))
}

fn parse_unit_decode_invert(dict: &Dict<'_>, channels: usize) -> Option<bool> {
    let obj = dict
        .get::<Object<'_>>(D)
        .or_else(|| dict.get::<Object<'_>>(DECODE));
    let Some(obj) = obj else {
        if dict.contains_key(D) || dict.contains_key(DECODE) {
            return None;
        }
        return Some(false);
    };
    let Object::Array(array) = obj else {
        return None;
    };
    let mut vals = array.iter::<Object<'_>>();
    let mut first_inv: Option<bool> = None;
    for _ in 0..channels {
        let (Some(Object::Number(a)), Some(Object::Number(b))) = (vals.next(), vals.next()) else {
            return None;
        };
        let inv = match (a.as_f32(), b.as_f32()) {
            (0.0, 1.0) => false,
            (1.0, 0.0) => true,
            _ => return None,
        };
        if *first_inv.get_or_insert(inv) != inv {
            return None;
        }
    }
    if vals.next().is_some() {
        return None;
    }
    Some(first_inv.unwrap_or(false))
}

/// Exact in-place TIFF (predictor 2) and PNG (predictors 10..=15) unfiltering matching
/// `hayro-syntax/src/filter/predictor.rs`.
pub(crate) fn apply_predictor_in_place(
    mut data: Vec<u8>,
    predictor: u32,
    colors: usize,
    bits_per_component: usize,
    columns: usize,
) -> Option<Vec<u8>> {
    if predictor == 1 {
        return Some(data);
    }
    if !matches!(bits_per_component, 1 | 2 | 4 | 8 | 16) {
        return None;
    }
    let bits_per_pixel = colors.checked_mul(bits_per_component)?;
    let row_len = columns.checked_mul(bits_per_pixel)?.div_ceil(8);
    if row_len == 0 {
        return None;
    }

    match predictor {
        2 => {
            for row in data.chunks_mut(row_len) {
                match bits_per_component {
                    8 => unfilter_png_row(1, colors, &[], row),
                    16 => {
                        let distance = 2 * colors;
                        if row.len() > distance {
                            for i in (distance..row.len() - 1).step_by(2) {
                                let left =
                                    u16::from_be_bytes([row[i - distance], row[i - distance + 1]]);
                                let val =
                                    u16::from_be_bytes([row[i], row[i + 1]]).wrapping_add(left);
                                row[i..i + 2].copy_from_slice(&val.to_be_bytes());
                            }
                        }
                    }
                    _ => {
                        let per_byte = 8 / bits_per_component;
                        let mask = (1u8 << bits_per_component) - 1;
                        let shift = |k: usize| 8 - bits_per_component * (k % per_byte + 1);
                        let num_components = (columns * colors).min(row.len() * per_byte);
                        for k in colors..num_components {
                            let left = row[(k - colors) / per_byte] >> shift(k - colors);
                            let byte = &mut row[k / per_byte];
                            let value = (*byte >> shift(k)).wrapping_add(left) & mask;
                            *byte = (*byte & !(mask << shift(k))) | (value << shift(k));
                        }
                    }
                }
            }
            Some(data)
        }
        10..=15 => {
            let bpp = bits_per_pixel.div_ceil(8);
            let mut src = 0usize;
            let mut dst = 0usize;
            while src < data.len() {
                let filter = data[src];
                let len = row_len.min(data.len() - src - 1);
                data.copy_within(src + 1..src + 1 + len, dst);
                let (done, rest) = data.split_at_mut(dst);
                let previous = &done[done.len().saturating_sub(row_len)..];
                if filter <= 4 {
                    unfilter_png_row(filter, bpp, previous, &mut rest[..len]);
                }
                src += row_len + 1;
                dst += len;
            }
            data.truncate(dst);
            Some(data)
        }
        _ => None,
    }
}

fn unfilter_png_row(filter: u8, bpp: usize, previous: &[u8], current: &mut [u8]) {
    match filter {
        0 => {}
        1 => {
            for i in bpp..current.len() {
                current[i] = current[i].wrapping_add(current[i - bpp]);
            }
        }
        2 => {
            for (c, &p) in current.iter_mut().zip(previous) {
                *c = c.wrapping_add(p);
            }
        }
        3 => {
            for i in 0..current.len() {
                let left = if i >= bpp { current[i - bpp] } else { 0 };
                let up = previous.get(i).copied().unwrap_or(0);
                current[i] = current[i].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8);
            }
        }
        4 => {
            for i in 0..current.len() {
                let a = if i >= bpp { current[i - bpp] } else { 0 };
                let b = previous.get(i).copied().unwrap_or(0);
                let c = if i >= bpp {
                    previous.get(i - bpp).copied().unwrap_or(0)
                } else {
                    0
                };
                current[i] = current[i].wrapping_add(paeth_predictor(a, b, c));
            }
        }
        _ => {}
    }
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a16 = i32::from(a);
    let b16 = i32::from(b);
    let c16 = i32::from(c);
    let p = a16 + b16 - c16;
    let pa = (p - a16).abs();
    let pb = (p - b16).abs();
    let pc = (p - c16).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_luma(len: usize, fill: u8) -> CachedImageData {
        CachedImageData::Luma8 {
            data: vec![fill; len],
            width: len as u32,
            height: 1,
            interpolate: false,
            scale_factors: (1.0, 1.0),
            alpha: None,
        }
    }

    fn key(id: u128) -> ImageCacheKey {
        ImageCacheKey {
            stream_key: id,
            is_stencil: false,
            jpx_target: None,
            draw_ordinal: None,
        }
    }

    #[test]
    fn lru_eviction_and_oversized_entry_never_exceed_budget() {
        let mut cache = ImageCache::with_budget(Vec::new(), 1000);

        // Insert two 400-byte entries (800 <= 1000).
        let _ = cache.insert_or_return(key(1), dummy_luma(400, 1));
        let _ = cache.insert_or_return(key(2), dummy_luma(400, 2));
        assert_eq!(cache.cached_bytes(), 800);
        assert_eq!(cache.entry_count(), 2);

        // Touch key(1) so key(2) becomes least-recently-used.
        assert!(cache.get(key(1)).is_some());

        // Inserting a 400-byte key(3) must evict key(2), keeping key(1) and key(3).
        let _ = cache.insert_or_return(key(3), dummy_luma(400, 3));
        assert_eq!(cache.cached_bytes(), 800);
        assert!(cache.get(key(1)).is_some());
        assert!(cache.get(key(2)).is_none());
        assert!(cache.get(key(3)).is_some());

        // Inserting an oversized entry (> 1000 bytes) returns it without retaining or evicting.
        let big = cache.insert_or_return(key(4), dummy_luma(1200, 4));
        assert_eq!(big.byte_len(), 1200);
        assert_eq!(cache.cached_bytes(), 800);
        assert!(cache.get(key(4)).is_none());
        assert!(cache.get(key(1)).is_some());
    }
}
