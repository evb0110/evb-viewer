//! Rectangle rendering for a long-lived viewer session. One conversion of a
//! page at its target size serves every rectangle cut from it, so concurrent
//! tiles of one page share one decode, and composed tiles equal the full-page
//! render by construction. Pages too large to retain are rendered per
//! rectangle by the decoder instead.
use crate::{
    render_cancellable, DjVuPage, Error, Mode, PixelFormat, Raster, Rectangle, RenderOptions,
    Result,
};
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
}

pub struct TileCache {
    budget: usize,
    /// Least recently used first. `None` records a page without the layer.
    entries: Vec<(TileKey, Option<Arc<Raster>>)>,
    decodes: u64,
}

impl TileCache {
    /// Retains converted pages up to `budget` bytes of RGB.
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            entries: Vec::new(),
            decodes: 0,
        }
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
    /// conversion and tile extraction. A cancelled page is never cached and
    /// never evicts previously cached pages; a finished page is kept.
    pub fn tile_cancellable<'p>(
        &mut self,
        key: TileKey,
        rotation: u16,
        rect: Rectangle,
        page: impl FnOnce() -> Result<&'p DjVuPage>,
        cancelled: impl Fn() -> bool + 'static,
    ) -> Result<Tile> {
        let check: Arc<dyn Fn() -> bool> = Arc::new(cancelled);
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
        }) = self.covering(key, upright, page, check.clone())?
        else {
            return Ok(Tile {
                bytes: vec![255; width * height * 4],
                present: false,
            });
        };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(width * height * 4)
            .map_err(|_| Error::Invalid("DjVu tile allocation failed"))?;
        for row in 0..height {
            if (row & 63) == 0 && check() {
                return Err(Error::Cancelled);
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
        page: impl FnOnce() -> Result<&'p DjVuPage>,
        cancelled: Arc<dyn Fn() -> bool>,
    ) -> Result<Option<Covering>> {
        let whole = |raster| Covering {
            raster,
            origin: (0, 0),
            stride: key.width * 3,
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
        let retain = bytes <= self.budget;
        let options = RenderOptions {
            mode: key.mode,
            pixel_format: PixelFormat::Rgb,
            target_width: Some(key.width),
            target_height: Some(key.height),
            rect: (!retain).then_some(upright),
        };
        let page = page()?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        self.decodes += 1;
        let raster = render_cancellable(page, &options, move || cancelled())?.map(Arc::new);
        if !retain {
            return Ok(raster.map(|raster| Covering {
                stride: raster.width * 3,
                raster,
                origin: (upright.x, upright.y),
            }));
        }
        let mut retained = self.retained_bytes() + raster.as_ref().map_or(0, |r| r.bytes.len());
        while retained > self.budget && !self.entries.is_empty() {
            let (_, evicted) = self.entries.remove(0);
            retained -= evicted.map_or(0, |r| r.bytes.len());
        }
        self.entries.push((key, raster.clone()));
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

    #[test]
    fn cancelled_conversion_stops_early_and_never_poisons_or_evicts_cache() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        for (name, width, height) in [
            ("photo-art.djvu", 240, 180),
            ("layered.djvu", 180, 120),
            ("bitonal-faint-pencil.djvu", 200, 140),
        ] {
            let mut document = Document::open(&fixture(name)).unwrap();
            let page = document.page(1, |_| unreachable!()).unwrap();
            let kept_key = TileKey {
                page: 1,
                mode: Mode::Color,
                width: 32,
                height: 24,
            };
            let target_key = TileKey {
                page: 1,
                mode: Mode::Color,
                width,
                height,
            };
            let rect = Rectangle {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            };
            // Budget fits only the target page OR the kept page, not both.
            let mut cache = TileCache::new(width * height * 3);
            let kept_tile = cache.tile(kept_key, 0, rect, || Ok(page)).unwrap();
            let kept_bytes = cache.retained_bytes();
            assert!(kept_bytes > 0);

            // Trip cancellation mid-conversion after a few checkpoints (after
            // entry check has passed and codec work has started).
            let polls = Arc::new(AtomicUsize::new(0));
            let polls_check = polls.clone();
            let cancelled = cache.tile_cancellable(
                target_key,
                0,
                rect,
                || Ok(page),
                move || polls_check.fetch_add(1, Ordering::AcqRel) >= 5,
            );
            assert!(
                matches!(cancelled, Err(Error::Cancelled)),
                "{name}: expected Error::Cancelled"
            );
            // Cancelled page was never inserted, and the previously cached
            // finished page was not evicted.
            assert_eq!(cache.retained_bytes(), kept_bytes, "{name}");
            let decodes_after_cancel = cache.decodes();
            let kept_again = cache.tile(kept_key, 0, rect, || Ok(page)).unwrap();
            assert_eq!(kept_again.bytes, kept_tile.bytes, "{name}");
            assert_eq!(cache.decodes(), decodes_after_cancel, "{name}");

            // A subsequent uncancelled render of the same page succeeds cleanly
            // (page layer cache was not poisoned) and matches the oracle.
            let expected = oracle(page, target_key).unwrap();
            let (_, _, want) = display(&expected, 0);
            let full = Rectangle {
                x: 0,
                y: 0,
                width,
                height,
            };
            let tile = cache.tile(target_key, 0, full, || Ok(page)).unwrap();
            assert!(tile.present, "{name}");
            assert_eq!(tile.bytes, want, "{name}");
            assert_eq!(cache.retained_bytes(), width * height * 3, "{name}");
        }
    }
}
