//! EVB: decoded and drawn raster images retained across the tiles of one page slice.
//!
//! Upstream hayro decodes, resamples and expands every image to an RGBA8
//! pixmap on each render. A tile session renders the same page many times, so
//! the slice keeps, per image, either its decoded pixels or the pixmap it drew
//! at the current zoom. The cache belongs to one `SinglePageSlice`: opening
//! another slice drops it, so a changed source is never served stale.

use std::rc::Rc;
use std::sync::Arc;

use hayro_interpret::hayro_syntax::object::dict::keys::{COLORSPACE, CS, MASK, SMASK};
use hayro_interpret::hayro_syntax::object::{Name, Object, Stream};
use hayro_interpret::hayro_syntax::Filter;
use hayro_interpret::{CacheKey, ImageData, LumaData, RasterImage};
use kurbo::Affine;
use rustc_hash::FxHashMap;
use vello_cpu::peniko::ImageQuality;
use vello_cpu::Pixmap;

/// Byte budget for everything one page slice retains here. A drawn pixmap
/// larger than this is never built whole; the renderer expands only the
/// region a tile shows.
pub(crate) const MAX_IMAGE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// A raster image decoded by hayro, exactly as `RasterImage::with_rgba` yields it.
pub(crate) struct DecodedRaster {
    pub(crate) image: ImageData,
    pub(crate) alpha: Option<LumaData>,
}

impl DecodedRaster {
    pub(crate) fn byte_len(&self) -> usize {
        let image = match &self.image {
            ImageData::Rgb(rgb) => rgb.data.capacity(),
            ImageData::Luma(luma) => luma.data.capacity(),
        };
        image + self.alpha.as_ref().map_or(0, |alpha| alpha.data.capacity())
    }
}

/// The whole pixmap upstream draws for an image under one transform, with
/// what is needed to draw it again exactly as upstream would.
pub(crate) struct DrawnImage {
    pub(crate) pixmap: Arc<Pixmap>,
    pub(crate) quality: ImageQuality,
    /// The decoded image's `scale_factors`.
    pub(crate) scale: Affine,
    /// Upstream's `additional_transform`: resampling and Type 3 padding.
    pub(crate) additional: Affine,
}

/// Identity of one decoded image within the slice.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ImageKey {
    stream: u128,
    /// JPX decodes at the resolution level nearest the drawn size.
    jpx_target: Option<(u32, u32)>,
}

/// An image drawn under one linear transform; translation only moves the
/// pixmap, so every tile at one zoom shares the entry.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DrawnKey {
    image: ImageKey,
    linear: [u64; 4],
    /// Type 3 glyph images carry a transparent border.
    padded: bool,
}

impl DrawnKey {
    pub(crate) fn new(image: ImageKey, transform: Affine, padded: bool) -> Self {
        let [a, b, c, d, _, _] = transform.as_coeffs();
        Self {
            image,
            linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
            padded,
        }
    }
}

struct Entry<T> {
    value: Rc<T>,
    bytes: usize,
    last_used: u64,
}

/// Least-recently-used decoded and drawn images under one byte budget.
pub(crate) struct ImageCache {
    decoded: FxHashMap<ImageKey, Entry<DecodedRaster>>,
    drawn: FxHashMap<DrawnKey, Entry<DrawnImage>>,
    bytes: usize,
    max_bytes: usize,
    clock: u64,
    /// Transfer functions come from the graphics state at the draw, so a page
    /// that sets any decodes the same stream differently per draw.
    enabled: bool,
}

impl ImageCache {
    pub(crate) fn new(page_sets_transfer_functions: bool) -> Self {
        Self {
            decoded: FxHashMap::default(),
            drawn: FxHashMap::default(),
            bytes: 0,
            max_bytes: MAX_IMAGE_CACHE_BYTES,
            clock: 0,
            enabled: !page_sets_transfer_functions,
        }
    }

    /// The key for `raster` drawn at `target`, or `None` when its decoded
    /// pixels can depend on the draw site.
    pub(crate) fn key(&self, raster: &RasterImage<'_>, target: (u32, u32)) -> Option<ImageKey> {
        if !self.enabled {
            return None;
        }
        let stream = raster.stream();
        let dict = stream.dict();
        // Inline images have no object number, and hashing their data would
        // cost about as much as decoding them.
        dict.obj_id()?;
        // A color space named by the image resolves through the resources in
        // scope at the draw (hayro#1311 compatibility), so it is per draw.
        if let Some(Object::Name(name)) = dict
            .get::<Object<'_>>(CS)
            .or_else(|| dict.get::<Object<'_>>(COLORSPACE))
        {
            if !is_device_color_space(&name) {
                return None;
            }
        }
        // Hayro selects a JPX resolution for the color and mask streams
        // independently, using the same target dimensions for both.
        let uses_jpx = stream.filters().contains(&Filter::JpxDecode)
            || dict
                .get::<Stream<'_>>(SMASK)
                .or_else(|| dict.get::<Stream<'_>>(MASK))
                .is_some_and(|mask| mask.filters().contains(&Filter::JpxDecode));
        let jpx_target = uses_jpx.then_some(target);
        Some(ImageKey {
            stream: raster.cache_key(),
            jpx_target,
        })
    }

    /// Whether a pixmap of `bytes` may be built whole and retained.
    pub(crate) fn fits(&self, bytes: usize) -> bool {
        bytes <= self.max_bytes
    }

    pub(crate) fn decoded(&mut self, key: ImageKey) -> Option<Rc<DecodedRaster>> {
        self.clock += 1;
        let entry = self.decoded.get_mut(&key)?;
        entry.last_used = self.clock;
        Some(entry.value.clone())
    }

    pub(crate) fn insert_decoded(
        &mut self,
        key: ImageKey,
        value: DecodedRaster,
    ) -> Rc<DecodedRaster> {
        let bytes = value.byte_len();
        let value = Rc::new(value);
        if self.make_room(bytes) {
            self.clock += 1;
            let entry = Entry {
                value: value.clone(),
                bytes,
                last_used: self.clock,
            };
            self.decoded.insert(key, entry);
            self.bytes += bytes;
        }
        value
    }

    pub(crate) fn drawn(&mut self, key: DrawnKey) -> Option<Rc<DrawnImage>> {
        self.clock += 1;
        let entry = self.drawn.get_mut(&key)?;
        entry.last_used = self.clock;
        Some(entry.value.clone())
    }

    /// Drop the decoded pixels `key` was drawn from.
    pub(crate) fn release_decoded(&mut self, key: DrawnKey) {
        if let Some(decoded) = self.decoded.remove(&key.image) {
            self.bytes -= decoded.bytes;
        }
    }

    /// Retain a whole drawn pixmap in place of its decoded source: tiles at
    /// this zoom need only the pixmap, and another zoom decodes once again.
    pub(crate) fn insert_drawn(&mut self, key: DrawnKey, value: DrawnImage) {
        self.release_decoded(key);
        let bytes = usize::from(value.pixmap.width()) * usize::from(value.pixmap.height()) * 4;
        if self.make_room(bytes) {
            self.clock += 1;
            let entry = Entry {
                value: Rc::new(value),
                bytes,
                last_used: self.clock,
            };
            self.drawn.insert(key, entry);
            self.bytes += bytes;
        }
    }

    /// Evict least recently used entries until `bytes` more fit. An entry
    /// larger than the whole budget is used once without being retained.
    fn make_room(&mut self, bytes: usize) -> bool {
        if bytes > self.max_bytes {
            return false;
        }
        while self.bytes + bytes > self.max_bytes {
            let oldest_decoded = self
                .decoded
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, entry)| (*key, entry.last_used));
            let oldest_drawn = self
                .drawn
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, entry)| (*key, entry.last_used));
            let freed = match (oldest_decoded, oldest_drawn) {
                (Some((key, used)), Some((_, drawn_used))) if used <= drawn_used => {
                    self.decoded.remove(&key).map(|entry| entry.bytes)
                }
                (_, Some((key, _))) => self.drawn.remove(&key).map(|entry| entry.bytes),
                (Some((key, _)), None) => self.decoded.remove(&key).map(|entry| entry.bytes),
                (None, None) => None,
            };
            let Some(freed) = freed else {
                return false;
            };
            self.bytes -= freed;
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, max_bytes: usize) {
        self.decoded.clear();
        self.drawn.clear();
        self.bytes = 0;
        self.max_bytes = max_bytes;
    }

    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn entry_counts(&self) -> (usize, usize) {
        (self.decoded.len(), self.drawn.len())
    }
}

fn is_device_color_space(name: &Name<'_>) -> bool {
    matches!(
        name.as_ref(),
        b"DeviceGray" | b"G" | b"DeviceRGB" | b"RGB" | b"DeviceCMYK" | b"CMYK"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro_interpret::LumaData;

    fn decoded(bytes: usize) -> DecodedRaster {
        DecodedRaster {
            image: ImageData::Luma(LumaData {
                data: vec![0; bytes],
                width: bytes as u32,
                height: 1,
                interpolate: false,
                scale_factors: (1.0, 1.0),
            }),
            alpha: None,
        }
    }

    fn key(stream: u128) -> ImageKey {
        ImageKey {
            stream,
            jpx_target: None,
        }
    }

    fn drawn(width: u16) -> DrawnImage {
        DrawnImage {
            pixmap: Arc::new(Pixmap::new(width, 1)),
            quality: ImageQuality::Low,
            scale: Affine::IDENTITY,
            additional: Affine::IDENTITY,
        }
    }

    #[test]
    fn decoded_image_and_alpha_charge_their_allocations() {
        let mut cache = ImageCache::new(false);
        let mut raster = decoded(400);
        let ImageData::Luma(gray) = &mut raster.image else {
            unreachable!()
        };
        gray.data.reserve_exact(200);
        let mut alpha = gray.clone();
        alpha.data.reserve_exact(200);
        raster.alpha = Some(alpha);
        // 800 visible bytes, but at least 1200 bytes retained.
        cache.set_budget(1100);
        cache.insert_decoded(key(1), raster);
        assert!(cache.decoded(key(1)).is_none());
    }

    #[test]
    fn retained_bytes_stay_within_the_budget_by_evicting_the_least_recently_used() {
        let mut cache = ImageCache::new(false);
        cache.set_budget(1000);
        cache.insert_decoded(key(1), decoded(400));
        cache.insert_decoded(key(2), decoded(400));
        assert!(cache.decoded(key(1)).is_some());
        cache.insert_decoded(key(3), decoded(400));
        assert_eq!(cache.retained_bytes(), 800);
        assert!(
            cache.decoded(key(2)).is_none(),
            "least recently used goes first"
        );
        assert!(cache.decoded(key(1)).is_some() && cache.decoded(key(3)).is_some());

        // Larger than the budget: used once, not retained, nothing evicted.
        let oversized = cache.insert_decoded(key(4), decoded(1001));
        assert_eq!(oversized.byte_len(), 1001);
        assert_eq!(cache.retained_bytes(), 800);
        assert!(cache.decoded(key(4)).is_none());

        // A drawn pixmap replaces its own decoded source.
        let at_zoom = DrawnKey::new(key(1), Affine::scale(0.5), false);
        cache.insert_drawn(at_zoom, drawn(100));
        assert!(cache.decoded(key(1)).is_none());
        assert!(cache.drawn(at_zoom).is_some());
        assert_eq!(cache.retained_bytes(), 400 + 400);
        assert_eq!(cache.entry_counts(), (1, 1));
        // Translation does not change the key; scale does.
        assert!(cache
            .drawn(DrawnKey::new(
                key(1),
                Affine::new([0.5, 0.0, 0.0, 0.5, 7.0, 9.0]),
                false
            ))
            .is_some());
        assert!(cache
            .drawn(DrawnKey::new(key(1), Affine::scale(0.6), false))
            .is_none());
    }
}
