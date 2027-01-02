//! Rectangle rendering for a long-lived viewer session. One conversion of a
//! page at its target size serves every rectangle cut from it, so concurrent
//! tiles of one page share one decode, and composed tiles equal the full-page
//! render by construction. Pages too large to retain are rendered per
//! rectangle by the decoder instead.
use crate::{
    dimensions, render::has_windows, render_cancellable, DjVuPage, Error, Mode, PixelFormat,
    Raster, Rectangle, RenderOptions, Result,
};
use scan_primitives::parallel::current_num_threads;
use std::sync::Arc;

/// One converted page: the page number, mode and upright target size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileKey {
    pub page: usize,
    pub mode: Mode,
    pub width: usize,
    pub height: usize,
}

/// A tile in RGBA8 with a stride of four bytes per pixel. `present` is false
/// when the page has no layer for the mode; the tile is then white, as the
/// full-page job renders it.
pub struct Tile {
    pub bytes: Vec<u8>,
    pub present: bool,
}

/// Converted RGB that covers a requested rectangle: the whole retained page,
/// or the rectangle alone when the page is too large to retain.
struct Covering {
    raster: Arc<Raster>,
    /// Upright position of the raster's first pixel.
    origin: (usize, usize),
    stride: usize,
    /// The raster is the requested tile, finished.
    done: bool,
}

pub struct TileCache {
    budget: usize,
    page_limit: usize,
    /// Least recently used first. `None` records a page without the layer.
    entries: Vec<(TileKey, Option<Arc<Raster>>)>,
    decodes: u64,
    #[cfg(test)]
    peak_reserved: usize,
}

impl TileCache {
    /// Retains converted pages up to `budget` bytes of RGB.
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            page_limit: budget,
            entries: Vec::new(),
            decodes: 0,
            #[cfg(test)]
            peak_reserved: 0,
        }
    }

    /// Allows one active page up to `bytes` to be retained alone (after
    /// evicting earlier pages) so scrolling a large page shares one decode.
    pub fn with_page_limit(mut self, bytes: usize) -> Self {
        self.page_limit = bytes.max(self.budget);
        self
    }

    #[cfg(test)]
    pub(crate) fn peak_reserved_bytes(&self) -> usize {
        self.peak_reserved
    }

    /// Calls to the decoder's renderer since the session opened.
    pub fn decodes(&self) -> u64 {
        self.decodes
    }

    pub fn retained_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter_map(|(_, raster)| raster.as_ref())
            .map(|raster| raster.bytes.len())
            .sum()
    }

    pub fn release(&mut self) {
        self.entries.clear();
    }

    /// Renders `rect`, measured on the page after a clockwise `rotation` of
    /// 0, 90, 180 or 270 degrees, to RGBA. `page` is called only when no
    /// retained conversion covers the request.
    pub fn tile<'p>(
        &mut self,
        key: TileKey,
        rotation: u16,
        rect: Rectangle,
        page: impl FnOnce() -> Result<&'p DjVuPage>,
    ) -> Result<Tile> {
        self.tile_cancellable(key, rotation, rect, page, || false)
    }

    /// Like [`tile`](Self::tile), polling `cancelled` cooperatively during
    /// conversion and tile extraction. A cancelled page is never cached;
    /// previously cached pages are evicted before decoding only when the new
    /// conversion would not fit within the cache budget alongside them, and a
    /// finished page is kept.
    pub fn tile_cancellable<'p>(
        &mut self,
        key: TileKey,
        rotation: u16,
        rect: Rectangle,
        page: impl FnOnce() -> Result<&'p DjVuPage>,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Tile> {
        let check: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(cancelled);
        if check() {
            return Err(Error::Cancelled);
        }
        let (w, h) = (key.width, key.height);
        let (display_w, display_h) = match rotation {
            0 | 180 => (w, h),
            90 | 270 => (h, w),
            _ => return Err(Error::Invalid("Invalid DjVu tile rotation")),
        };
        let Rectangle {
            x,
            y,
            width,
            height,
        } = rect;
        if width == 0
            || height == 0
            || x >= display_w
            || y >= display_h
            || width > display_w - x
            || height > display_h - y
        {
            return Err(Error::Invalid("Invalid DjVu render rectangle"));
        }
        let upright = match rotation {
            90 => Rectangle {
                x: y,
                y: h - x - width,
                width: height,
                height: width,
            },
            180 => Rectangle {
                x: w - x - width,
                y: h - y - height,
                width,
                height,
            },
            270 => Rectangle {
                x: w - y - height,
                y: x,
                width: height,
                height: width,
            },
            _ => rect,
        };
        let Some(Covering {
            raster: source,
            origin,
            stride,
            done,
        }) = self.covering(key, upright, rotation == 0, page, check.clone())?
        else {
            return Ok(Tile {
                bytes: vec![255; width * height * 4],
                present: false,
            });
        };
        if done {
            return Ok(Tile {
                bytes: Arc::try_unwrap(source).map_or_else(|r| r.bytes.clone(), |r| r.bytes),
                present: true,
            });
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(width * height * 4)
            .map_err(|_| Error::Invalid("DjVu tile allocation failed"))?;
        for row in 0..height {
            if (row & 63) == 0 && check() {
                return Err(Error::Cancelled);
            }
            if rotation == 0 {
                let at = (y + row - origin.1) * stride + (x - origin.0) * 3;
                let row = source.bytes[at..at + width * 3].as_chunks::<3>().0;
                bytes.extend(row.iter().flat_map(|&[r, g, b]| [r, g, b, 255]));
                continue;
            }
            for col in 0..width {
                // Upright coordinates of display pixel (x + col, y + row).
                let (dx, dy) = (x + col, y + row);
                let (ux, uy) = match rotation {
                    90 => (dy, h - 1 - dx),
                    180 => (w - 1 - dx, h - 1 - dy),
                    270 => (w - 1 - dy, dx),
                    _ => (dx, dy),
                };
                let at = (uy - origin.1) * stride + (ux - origin.0) * 3;
                bytes.extend_from_slice(&source.bytes[at..at + 3]);
                bytes.push(255);
            }
        }
        Ok(Tile {
            bytes,
            present: true,
        })
    }

    /// Converted RGB covering `upright`, decoding the page on a miss.
    fn covering<'p>(
        &mut self,
        key: TileKey,
        upright: Rectangle,
        as_shown: bool,
        page: impl FnOnce() -> Result<&'p DjVuPage>,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Option<Covering>> {
        let whole = |raster| Covering {
            raster,
            origin: (0, 0),
            stride: key.width * 3,
            done: false,
        };
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key) {
            let entry = self.entries.remove(index);
            let raster = entry.1.clone();
            self.entries.push(entry);
            return Ok(raster.map(whole));
        }
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let bytes = key
            .width
            .checked_mul(key.height)
            .and_then(|pixels| pixels.checked_mul(3))
            .ok_or(Error::Invalid("DjVu target dimensions exceed limit"))?;
        let page = page()?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        // The page's own layers answer an enlarged rectangle at once and take
        // far less memory than the whole enlarged page. With fewer threads,
        // scrolling through a page made before is faster.
        let (w, h, _) = dimensions(page);
        let enlarged = key.width >= w
            && key.height >= h
            && current_num_threads() >= 4
            && has_windows(page, key.mode);
        let retain = bytes <= self.page_limit && !enlarged;
        let options = RenderOptions {
            mode: key.mode,
            pixel_format: if retain || !as_shown {
                PixelFormat::Rgb
            } else {
                PixelFormat::Rgba
            },
            target_width: Some(key.width),
            target_height: Some(key.height),
            rect: (!retain).then_some(upright),
        };
        if retain {
            // Make room before allocating the new conversion whenever old
            // pictures and the new one would exceed the budget together, so
            // peak reserved memory never doubles past `self.budget` (or keeps
            // only this page alone when it is between `budget` and `page_limit`).
            // If both fit, existing pictures stay cached through a cancellation.
            let limit = self.budget.saturating_sub(bytes);
            while self.retained_bytes() > limit && !self.entries.is_empty() {
                self.entries.remove(0);
            }
            #[cfg(test)]
            {
                self.peak_reserved = self.peak_reserved.max(self.retained_bytes() + bytes);
            }
        }
        self.decodes += 1;
        let raster = render_cancellable(page, &options, move || cancelled())?.map(Arc::new);
        if !retain {
            return Ok(raster.map(|raster| Covering {
                stride: raster.width * 3,
                raster,
                origin: (upright.x, upright.y),
                done: as_shown,
            }));
        }
        self.entries.push((key, raster.clone()));
        #[cfg(test)]
        {
            self.peak_reserved = self.peak_reserved.max(self.retained_bytes());
        }
        Ok(raster.map(whole))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{render, Document};
    use std::path::Path;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/djvu/sources")
                .join(name),
        )
        .unwrap()
    }

    /// Upright RGB of the whole page at the target size, as the job renders it.
    fn oracle(page: &DjVuPage, key: TileKey) -> Option<Raster> {
        render(
            page,
            &RenderOptions {
                mode: key.mode,
                target_width: Some(key.width),
                target_height: Some(key.height),
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// Rotates upright RGB clockwise into display RGBA.
    fn display(raster: &Raster, rotation: u16) -> (usize, usize, Vec<u8>) {
        let (w, h) = (raster.width, raster.height);
        let (dw, dh) = if rotation.is_multiple_of(180) {
            (w, h)
        } else {
            (h, w)
        };
        let mut out = vec![0; dw * dh * 4];
        for uy in 0..h {
            for ux in 0..w {
                let (dx, dy) = match rotation {
                    90 => (h - 1 - uy, ux),
                    180 => (w - 1 - ux, h - 1 - uy),
                    270 => (uy, w - 1 - ux),
                    _ => (ux, uy),
                };
                let at = (dy * dw + dx) * 4;
                out[at..at + 3].copy_from_slice(&raster.bytes[(uy * w + ux) * 3..][..3]);
                out[at + 3] = 255;
            }
        }
        (dw, dh, out)
    }

    /// Composes the display page from uneven tiles and compares it with the
    /// rotated full-page render, with and without a retained conversion.
    fn composes(name: &str, key: TileKey) {
        let mut document = Document::open(&fixture(name)).unwrap();
        let page = document.page(key.page, |_| unreachable!()).unwrap();
        let expected = oracle(page, key).expect("the page has the layer");
        for budget in [usize::MAX, 0] {
            for rotation in [0, 90, 180, 270] {
                let mut cache = TileCache::new(budget);
                let (dw, dh, want) = display(&expected, rotation);
                let mut got = vec![0; dw * dh * 4];
                let (step_x, step_y) = (dw.div_ceil(3).max(1), dh.div_ceil(2).max(1));
                for y in (0..dh).step_by(step_y) {
                    for x in (0..dw).step_by(step_x) {
                        let rect = Rectangle {
                            x,
                            y,
                            width: step_x.min(dw - x),
                            height: step_y.min(dh - y),
                        };
                        let tile = cache.tile(key, rotation, rect, || Ok(page)).unwrap();
                        assert!(tile.present);
                        for row in 0..rect.height {
                            let at = ((y + row) * dw + x) * 4;
                            got[at..at + rect.width * 4].copy_from_slice(
                                &tile.bytes[row * rect.width * 4..][..rect.width * 4],
                            );
                        }
                    }
                }
                assert!(
                    got == want,
                    "{name} {key:?} budget {budget} rotation {rotation}"
                );
                let tiles = dw.div_ceil(step_x) * dh.div_ceil(step_y);
                let decodes = if budget == 0 { tiles as u64 } else { 1 };
                assert_eq!(cache.decodes(), decodes);
            }
        }
    }

    #[test]
    fn composed_tiles_equal_the_full_page_render() {
        for (name, width, height) in [
            ("layered.djvu", 37, 23),
            ("bitonal-faint-pencil.djvu", 101, 67),
            ("color-text-stamps-maps.djvu", 211, 157),
            ("photo-art.djvu", 64, 48),
        ] {
            composes(
                name,
                TileKey {
                    page: 1,
                    mode: Mode::Color,
                    width,
                    height,
                },
            );
        }
    }

    #[test]
    fn missing_layer_is_white_and_retained_once() {
        let mut document = Document::open(&fixture("photo-art.djvu")).unwrap();
        let page = document.page(1, |_| unreachable!()).unwrap();
        let mut cache = TileCache::new(usize::MAX);
        let key = TileKey {
            page: 1,
            mode: Mode::Mask,
            width: 13,
            height: 7,
        };
        let rect = Rectangle {
            x: 1,
            y: 2,
            width: 5,
            height: 3,
        };
        for _ in 0..2 {
            let tile = cache.tile(key, 0, rect, || Ok(page)).unwrap();
            assert!(!tile.present);
            assert_eq!(tile.bytes, vec![255; 5 * 3 * 4]);
        }
        assert_eq!(cache.decodes(), 1);
        assert!(cache
            .tile(key, 45, rect, || Ok(page))
            .is_err_and(|error| error.to_string().contains("rotation")));
        let outside = Rectangle { x: 10, ..rect };
        assert!(cache.tile(key, 0, outside, || Ok(page)).is_err());
    }

    #[test]
    fn retention_stays_within_budget() {
        let mut document = Document::open(&fixture("layered.djvu")).unwrap();
        let page = document.page(1, |_| unreachable!()).unwrap();
        let key = |width| TileKey {
            page: 1,
            mode: Mode::Color,
            width,
            height: 10,
        };
        let rect = Rectangle {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        };
        let mut cache = TileCache::new(2 * 20 * 10 * 3);
        for width in [20, 20, 19, 18, 20] {
            cache.tile(key(width), 0, rect, || Ok(page)).unwrap();
            assert!(cache.retained_bytes() <= 2 * 20 * 10 * 3);
        }
        // 20 hit once, then 19 and 18 pushed it out, so it converted again.
        assert_eq!(cache.decodes(), 4);
        cache.release();
        assert_eq!(cache.retained_bytes(), 0);
    }

    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        if payload.len() & 1 != 0 {
            out.push(0);
        }
        out
    }

    fn form(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + body.len() + (body.len() & 1));
        out.extend_from_slice(b"FORM");
        out.extend_from_slice(&((4 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        if body.len() & 1 != 0 {
            out.push(0);
        }
        out
    }

    /// Builds a 2-page bundled DJVM whose pages share a `Djbz` dictionary and
    /// place >100 JB2 symbols each so cold JB2 decoding passes the 64-record
    /// cancellation checkpoint inside `djvu-jb2`.
    fn build_shared_djbz_two_page_djvm() -> Vec<u8> {
        use djvu_rs::Bitmap;

        let make_glyph = |pattern: u8| {
            let mut bm = Bitmap::new(6, 8);
            for y in 0..8 {
                for x in 0..6 {
                    let on = match pattern {
                        0 => x == 0 || x == 5 || y == 0 || y == 7,
                        1 => x == 2 || x == 3 || y == 3 || y == 4,
                        _ => (x + y) % 2 == 0,
                    };
                    if on {
                        bm.set(x, y, true);
                    }
                }
            }
            bm
        };
        let shared_symbols = vec![make_glyph(0), make_glyph(1), make_glyph(2)];
        let blit = |dst: &mut Bitmap, glyph: &Bitmap, ox: u32, oy: u32| {
            for y in 0..glyph.height {
                for x in 0..glyph.width {
                    if glyph.get(x, y) {
                        dst.set(ox + x, oy + y, true);
                    }
                }
            }
        };
        let make_page_bitmap = |variant: usize| {
            let mut bm = Bitmap::new(240, 180);
            for row in 0..10u32 {
                for col in 0..12u32 {
                    let idx = (row as usize + col as usize + variant) % shared_symbols.len();
                    blit(&mut bm, &shared_symbols[idx], 8 + col * 18, 8 + row * 16);
                }
            }
            bm
        };
        let djbz_bytes = djvu_rs::jb2::encode::encode_jb2_djbz(&shared_symbols);
        let sjbz1 = djvu_rs::jb2::encode::encode_jb2_dict_with_shared(
            &make_page_bitmap(0),
            &shared_symbols,
        );
        let sjbz2 = djvu_rs::jb2::encode::encode_jb2_dict_with_shared(
            &make_page_bitmap(1),
            &shared_symbols,
        );

        let dict_form = form(b"DJVI", &chunk(b"Djbz", &djbz_bytes));
        let make_page_form = |sjbz: &[u8]| {
            let mut info = [240u16.to_be_bytes(), 180u16.to_be_bytes()].concat();
            info.extend_from_slice(&[26, 0, 44, 1, 22, 1]); // v26, 300 DPI, gamma 2.2
            let mut body = Vec::new();
            body.extend_from_slice(&chunk(b"INFO", &info));
            body.extend_from_slice(&chunk(b"INCL", b"dict.djbz"));
            body.extend_from_slice(&chunk(b"Sjbz", sjbz));
            form(b"DJVU", &body)
        };
        let page1_form = make_page_form(&sjbz1);
        let page2_form = make_page_form(&sjbz2);

        let forms = [&dict_form, &page1_form, &page2_form];
        let mut dirm_plain = Vec::new();
        for f in forms {
            let size = f.len();
            dirm_plain.extend_from_slice(&[
                ((size >> 16) & 0xFF) as u8,
                ((size >> 8) & 0xFF) as u8,
                (size & 0xFF) as u8,
            ]);
        }
        dirm_plain.extend_from_slice(&[0, 1, 1]); // include, page, page
        dirm_plain.extend_from_slice(b"dict.djbz\0page1.djvu\0page2.djvu\0");
        let dirm_bzz = djvu_rs::bzz_encode::bzz_encode(&dirm_plain);

        let dirm_payload_len = 3 + 4 * forms.len() + dirm_bzz.len();
        let dirm_padded = dirm_payload_len + (dirm_payload_len & 1);
        let mut dirm = Vec::with_capacity(dirm_payload_len);
        dirm.push(0x81); // bundled, version 1
        dirm.extend_from_slice(&(forms.len() as u16).to_be_bytes());
        let mut off = 16 + 8 + dirm_padded;
        for f in forms {
            dirm.extend_from_slice(&(off as u32).to_be_bytes());
            off += f.len() + (f.len() & 1);
        }
        dirm.extend_from_slice(&dirm_bzz);

        let mut body = Vec::new();
        body.extend_from_slice(&chunk(b"DIRM", &dirm));
        for f in forms {
            body.extend_from_slice(f);
            if f.len() & 1 != 0 {
                body.push(0);
            }
        }
        let mut out = Vec::with_capacity(16 + body.len());
        out.extend_from_slice(b"AT&T");
        out.extend_from_slice(&form(b"DJVM", &body));
        out
    }

    #[test]
    fn cancelled_conversion_honors_budget_peak_and_keeps_cached_when_both_fit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut document = Document::open(&fixture("photo-art.djvu")).unwrap();
        let page = document.page(1, |_| unreachable!()).unwrap();
        let rect = Rectangle {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        };
        let key_a = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 120,
            height: 90,
        };
        let key_b = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 118,
            height: 90,
        };
        let key_small = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 32,
            height: 24,
        };
        let target_bytes = key_a.width * key_a.height * 3;
        let small_bytes = key_small.width * key_small.height * 3;

        // 1. Tight budget (fits only one full conversion): evicts BEFORE
        // decoding so peak reserved memory never doubles past `budget`, both
        // when the new conversion finishes and when it cancels mid-decode.
        let mut tight = TileCache::new(target_bytes);
        tight.tile(key_a, 0, rect, || Ok(page)).unwrap();
        assert_eq!(tight.retained_bytes(), target_bytes);
        tight.tile(key_b, 0, rect, || Ok(page)).unwrap();
        assert!(
            tight.peak_reserved_bytes() <= target_bytes,
            "peak reserved {} exceeded tight budget {}",
            tight.peak_reserved_bytes(),
            target_bytes
        );

        let polls = Arc::new(AtomicUsize::new(0));
        let polls_check = polls.clone();
        let cancelled = tight.tile_cancellable(
            key_a,
            0,
            rect,
            || Ok(page),
            move || polls_check.fetch_add(1, Ordering::AcqRel) >= 5,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(
            tight.peak_reserved_bytes() <= target_bytes,
            "peak reserved {} exceeded tight budget {} on cancel",
            tight.peak_reserved_bytes(),
            target_bytes
        );
        assert_eq!(
            tight.retained_bytes(),
            0,
            "tight budget must evict before decoding and never cache the cancelled page"
        );

        // 2. Roomy budget (both old and new fit together): existing cached page
        // stays intact through a cancellation without extra decodes.
        let roomy_budget = small_bytes + target_bytes;
        let mut roomy = TileCache::new(roomy_budget);
        let kept_tile = roomy.tile(key_small, 0, rect, || Ok(page)).unwrap();
        assert_eq!(roomy.retained_bytes(), small_bytes);

        let polls = Arc::new(AtomicUsize::new(0));
        let polls_check = polls.clone();
        let cancelled = roomy.tile_cancellable(
            key_a,
            0,
            rect,
            || Ok(page),
            move || polls_check.fetch_add(1, Ordering::AcqRel) >= 5,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(roomy.peak_reserved_bytes() <= roomy_budget);
        assert_eq!(roomy.retained_bytes(), small_bytes);
        let decodes_after = roomy.decodes();
        let kept_again = roomy.tile(key_small, 0, rect, || Ok(page)).unwrap();
        assert_eq!(kept_again.bytes, kept_tile.bytes);
        assert_eq!(roomy.decodes(), decodes_after);
    }

    #[test]
    fn cold_iw44_and_jb2_cancel_never_poison_page_or_shared_dictionary() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Cold IW44 cancel on a fresh, never-warmed document.
        let iw44_bytes = fixture("photo-art.djvu");
        let iw44_key = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 240,
            height: 180,
        };
        let iw44_full = Rectangle {
            x: 0,
            y: 0,
            width: iw44_key.width,
            height: iw44_key.height,
        };
        let mut iw44_doc = Document::open(&iw44_bytes).unwrap();
        let mut iw44_cache = TileCache::new(iw44_key.width * iw44_key.height * 3);
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_check = polls.clone();
        // 5 wrapper checks precede `djvu-iw44::decode_chunk`; threshold 10
        // cancels strictly inside the cold IW44 slice decoder.
        let cancelled = iw44_cache.tile_cancellable(
            iw44_key,
            0,
            iw44_full,
            || iw44_doc.page(1, |_| unreachable!()),
            move || polls_check.fetch_add(1, Ordering::AcqRel) >= 10,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(
            polls.load(Ordering::Acquire) > 10,
            "cancel must fire inside cold IW44 decode, got {} polls",
            polls.load(Ordering::Acquire)
        );
        assert_eq!(iw44_cache.retained_bytes(), 0);

        let retried = iw44_cache
            .tile(iw44_key, 0, iw44_full, || {
                iw44_doc.page(1, |_| unreachable!())
            })
            .unwrap();
        assert!(retried.present);

        // Compare against an independent uncancelled document.
        let mut iw44_oracle_doc = Document::open(&iw44_bytes).unwrap();
        let iw44_oracle_page = iw44_oracle_doc.page(1, |_| unreachable!()).unwrap();
        let (_, _, iw44_want) = display(&oracle(iw44_oracle_page, iw44_key).unwrap(), 0);
        assert_eq!(retried.bytes, iw44_want);

        // 2. Cold JB2 cancel on a fresh 2-page DJVM sharing a Djbz dictionary.
        let djvm_bytes = build_shared_djbz_two_page_djvm();
        let jb2_key1 = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 120,
            height: 90,
        };
        let jb2_key2 = TileKey {
            page: 2,
            ..jb2_key1
        };
        let jb2_full = Rectangle {
            x: 0,
            y: 0,
            width: jb2_key1.width,
            height: jb2_key1.height,
        };
        let mut jb2_doc = Document::open(&djvm_bytes).unwrap();
        let mut jb2_cache = TileCache::new(jb2_key1.width * jb2_key1.height * 3 * 2);
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_check = polls.clone();
        // Wrapper checks (5) + JB2 entry (1) + record 0 (1) = 7 polls before
        // record 64; threshold 7 cancels strictly inside cold JB2 decoding
        // after the shared Djbz dictionary has been decoded.
        let cancelled = jb2_cache.tile_cancellable(
            jb2_key1,
            0,
            jb2_full,
            || jb2_doc.page(1, |_| unreachable!()),
            move || polls_check.fetch_add(1, Ordering::AcqRel) >= 7,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(
            polls.load(Ordering::Acquire) > 7,
            "cancel must fire inside cold JB2 decode, got {} polls",
            polls.load(Ordering::Acquire)
        );
        assert_eq!(jb2_cache.retained_bytes(), 0);

        let page1_retry = jb2_cache
            .tile(jb2_key1, 0, jb2_full, || {
                jb2_doc.page(1, |_| unreachable!())
            })
            .unwrap();
        let page2_shared = jb2_cache
            .tile(jb2_key2, 0, jb2_full, || {
                jb2_doc.page(2, |_| unreachable!())
            })
            .unwrap();
        assert!(page1_retry.present && page2_shared.present);

        // Compare both pages against an independent uncancelled document.
        let mut jb2_oracle_doc = Document::open(&djvm_bytes).unwrap();
        let (_, _, want1) = display(
            &oracle(
                jb2_oracle_doc.page(1, |_| unreachable!()).unwrap(),
                jb2_key1,
            )
            .unwrap(),
            0,
        );
        let (_, _, want2) = display(
            &oracle(
                jb2_oracle_doc.page(2, |_| unreachable!()).unwrap(),
                jb2_key2,
            )
            .unwrap(),
            0,
        );
        assert_eq!(page1_retry.bytes, want1);
        assert_eq!(page2_shared.bytes, want2);
        assert_ne!(
            want1, want2,
            "page 2 must render its own glyphs from the shared Djbz dictionary"
        );
    }

    #[test]
    fn page_limit_retains_one_oversized_page_after_evicting_prior_pages() {
        let bytes = fixture("photo-art.djvu");
        let mut doc = Document::open(&bytes).unwrap();
        let page = doc.page(1, |_| unreachable!()).unwrap();
        let small = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 32,
            height: 24,
        };
        let large = TileKey {
            page: 1,
            mode: Mode::Color,
            width: 120,
            height: 90,
        };
        let small_bytes = small.width * small.height * 3;
        let large_bytes = large.width * large.height * 3;
        let budget = large_bytes / 2;
        assert!(small_bytes <= budget && large_bytes > budget);

        let mut cache = TileCache::new(budget).with_page_limit(large_bytes);
        cache
            .tile(
                small,
                0,
                Rectangle {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 16,
                },
                || Ok(page),
            )
            .unwrap();
        assert_eq!(cache.retained_bytes(), small_bytes);

        let first = cache
            .tile(
                large,
                0,
                Rectangle {
                    x: 0,
                    y: 0,
                    width: 60,
                    height: 45,
                },
                || Ok(page),
            )
            .unwrap();
        assert_eq!(cache.decodes(), 2);
        assert_eq!(cache.retained_bytes(), large_bytes);
        assert_eq!(cache.peak_reserved_bytes(), large_bytes);

        // Second tile of the same oversized page reuses the retained conversion.
        let second = cache
            .tile(
                large,
                0,
                Rectangle {
                    x: 60,
                    y: 45,
                    width: 60,
                    height: 45,
                },
                || Ok(page),
            )
            .unwrap();
        assert!(first.present && second.present);
        assert_eq!(cache.decodes(), 2);

        // A later page evicts the oversized page so multi-page retention stays within budget.
        cache
            .tile(
                small,
                0,
                Rectangle {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 16,
                },
                || Ok(page),
            )
            .unwrap();
        assert_eq!(cache.retained_bytes(), small_bytes);
    }
}
