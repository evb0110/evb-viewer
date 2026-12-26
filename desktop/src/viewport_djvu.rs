//! DjVu geometry and the rectangle protocol for the shared viewport. The page's text is read and
//! painted by `selection::layer`, as in a PDF.
use crate::{
    engine::{DjvuCounters, DjvuDocument, DjvuPageSize, DjvuTile, Error},
    layout::{PageBox, page_transform},
    session::DjvuTileRequest,
    tiles::TileKey,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone)]
pub struct Djvu {
    /// Names, resolved paths and identities as opened. Export never grants new siblings.
    pub components: Arc<[(crate::engine::ComponentGrant, String)]>,
    pub counters: DjvuCounters,
    unavailable: BTreeSet<u32>,
    /// Pages whose raw pixels are turned to show upright, by degrees.
    pub turns: Arc<BTreeMap<u32, u16>>,
    /// Normalized read-only outline entries from `{"op": "outline"}` (SB-B3); `None` when unavailable.
    pub outline: Option<Arc<Vec<Value>>>,
    /// Representative source DPI of the opened DjVu pages (for DjVu Convert dialog).
    pub source_dpi: Option<u32>,
}

/// The engine reports upright image pixels. As in resolveDjvuPageSizeInPoints,
/// a page occupies 72 points per inch irrespective of its scan resolution.
fn page_box(size: &DjvuPageSize) -> PageBox {
    let dpi = if size.dpi == 0 { 300 } else { size.dpi };
    PageBox {
        view_box: [0., 0., f64::from(size.width), f64::from(size.height)],
        rotation: 0,
        user_unit: 72. / f64::from(dpi),
    }
}

impl Djvu {
    pub fn new(document: DjvuDocument) -> Result<(Self, Vec<PageBox>), Error> {
        // Keep the slot of an unreadable component. Removing it would
        // silently direct every subsequent request to the preceding page.
        let placeholder = document
            .pages
            .iter()
            .flatten()
            .next()
            .map(page_box)
            .ok_or_else(|| {
                let code = if document.doc_type == "indirect" {
                    "component"
                } else {
                    "djvu"
                };
                Error::new(code, "no readable pages")
            })?;
        let mut unavailable = BTreeSet::new();
        let pages = document
            .pages
            .iter()
            .enumerate()
            .map(|(index, size)| match size {
                Some(size) => page_box(size),
                None => {
                    unavailable.insert(index as u32 + 1);
                    placeholder
                }
            })
            .collect();
        let turns = (1..)
            .zip(document.pages.iter())
            .filter_map(|(page, size)| Some((page, size.as_ref()?.rotation)))
            .filter(|(_, rotation)| *rotation != 0)
            .collect();
        let source_dpi = document
            .pages
            .iter()
            .flatten()
            .map(|size| if size.dpi == 0 { 300 } else { size.dpi })
            .next();
        Ok((
            Self {
                components: Arc::default(),
                counters: DjvuCounters {
                    epoch: document.epoch,
                    ..Default::default()
                },
                unavailable,
                turns: Arc::new(turns),
                outline: Some(Arc::default()),
                source_dpi,
            },
            pages,
        ))
    }

    pub fn unavailable(&self, page: u32) -> bool {
        self.unavailable.contains(&page)
    }

    pub fn refuse(&mut self, page: u32) {
        self.unavailable.insert(page);
    }

    pub fn accept(&mut self, pending: Option<&TileKey>, tile: &DjvuTile) -> Result<(), Error> {
        let rect_matches = pending.is_some_and(|key| {
            if key.crop == 0 {
                key.rect == tile.rect
            } else {
                key.rect[2] == tile.rect[2] && key.rect[3] == tile.rect[3]
            }
        });
        if tile.counters.epoch != self.counters.epoch || !rect_matches {
            return Err(Error::new("protocol", "unexpected DjVu tile or session"));
        }
        self.counters = tile.counters;
        Ok(())
    }
}

pub fn request(key: &TileKey, generation: u64) -> DjvuTileRequest {
    DjvuTileRequest {
        generation,
        page: key.page,
        width: key.raster.0,
        height: key.raster.1,
        rotation: key.rotation,
        rect: key.rect,
    }
}

/// Builds a DjVu tile request for `key`. When reading margins are hidden
/// (`key.crop != 0`), maps the cropped tile rectangle into the full page's
/// raster coordinates so the engine renders the exact sub-region without
/// changing the file or protocol.
pub fn request_for_page(
    key: &TileKey,
    full_page: PageBox,
    display_page: PageBox,
    generation: u64,
) -> DjvuTileRequest {
    if key.crop == 0 || full_page.view_box == display_page.view_box {
        return request(key, generation);
    }
    let scale = f64::from_bits(key.scale);
    let (full_mat, full_w_f, full_h_f) =
        page_transform(full_page.view_box, full_page.user_unit, scale, key.rotation);
    let (disp_mat, _, _) = page_transform(
        display_page.view_box,
        display_page.user_unit,
        scale,
        key.rotation,
    );
    let dx = (full_mat[4] - disp_mat[4]).round().max(0.0) as u32;
    let dy = (full_mat[5] - disp_mat[5]).round().max(0.0) as u32;
    let full_w = (full_w_f.round().max(1.0) as u32).max(key.rect[2]);
    let full_h = (full_h_f.round().max(1.0) as u32).max(key.rect[3]);
    let x = dx
        .saturating_add(key.rect[0])
        .min(full_w.saturating_sub(key.rect[2]));
    let y = dy
        .saturating_add(key.rect[1])
        .min(full_h.saturating_sub(key.rect[3]));
    DjvuTileRequest {
        generation,
        page: key.page,
        width: full_w,
        height: full_h,
        rotation: key.rotation,
        rect: [x, y, key.rect[2], key.rect[3]],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout::pixel_grid,
        ledger::{Ledger, Policy},
        tiles::{self, Delivery, Tiles},
    };

    #[test]
    fn only_an_unreadable_indirect_index_asks_for_components() {
        for (kind, code) in [("indirect", "component"), ("single", "djvu")] {
            let result = Djvu::new(DjvuDocument {
                epoch: 1,
                page_count: 1,
                doc_type: kind.into(),
                pages: vec![None],
            });
            assert_eq!(result.err().unwrap().code, code, "{kind}");
        }
    }

    fn book() -> (Djvu, Vec<PageBox>) {
        Djvu::new(DjvuDocument {
            epoch: 2,
            page_count: 3,
            doc_type: "indirect".into(),
            pages: vec![
                Some(DjvuPageSize {
                    width: 612,
                    height: 792,
                    dpi: 72,
                    rotation: 0,
                }),
                None,
                Some(DjvuPageSize {
                    width: 2550,
                    height: 3300,
                    dpi: 300,
                    rotation: 0,
                }),
            ],
        })
        .unwrap()
    }

    fn key(document: u64, rect: [u32; 4]) -> TileKey {
        TileKey {
            document,
            revision: "revision".into(),
            appearance: 0,
            crop: 0,
            page: 3,
            rotation: 90,
            scale: (2.1_f64 * 1.25).to_bits(),
            raster: (2079, 1606),
            rect,
        }
    }

    #[test]
    fn mixed_dpi_keeps_physical_size_and_a_missing_component_keeps_its_number() {
        let (view, pages) = book();
        assert_eq!(pages.len(), 3);
        assert!(view.unavailable(2));
        assert!(!view.unavailable(3));
        assert_eq!(pages[0].turned_size(0), (612., 792.));
        assert_eq!(pages[2].turned_size(0), pages[0].turned_size(0));
        let (width, height) = pages[2].turned_size(90);
        let grid = pixel_grid(width * 2.1, height * 2.1, 1.25);
        let mut edge = key(1, [2048, 1536, 31, 70]);
        edge.raster = (grid.pixel_width, grid.pixel_height);
        let sent = request(&edge, 42);
        assert_eq!((sent.page, sent.generation, sent.rotation), (3, 42, 90));
        assert_eq!((sent.width, sent.height), (2079, 1606));
        assert_eq!(sent.rect, [2048, 1536, 31, 70]);
        let mut other = edge.clone();
        other.raster.1 += 1;
        assert!(!edge.same_raster(&other));
    }

    #[test]
    fn wrong_epoch_or_shifted_rectangle_cannot_satisfy_a_request() {
        let (mut view, _) = book();
        let pending = key(1, [512, 0, 1, 1]);
        let mut tile = DjvuTile {
            generation: 4,
            rect: pending.rect,
            present: true,
            counters: DjvuCounters {
                epoch: 1,
                ..Default::default()
            },
            pixels: vec![255; 4],
        };
        assert!(view.accept(Some(&pending), &tile).is_err());
        tile.counters.epoch = 2;
        tile.rect[0] = 0;
        assert!(view.accept(Some(&pending), &tile).is_err());
        tile.rect = pending.rect;
        assert!(view.accept(None, &tile).is_err());
        view.accept(Some(&pending), &tile).unwrap();
    }

    #[test]
    fn jumped_and_closed_djvu_tiles_stay_within_the_viewport_budget() {
        let mut ledger = Ledger::new(Policy::CONSTRAINED);
        for id in 1..=10 {
            let mut cache = Tiles::default();
            let grid = tiles::grid(2079, 1606, [0, 0, 2079, 1606], 512);
            cache.plan(
                grid.iter().map(|rect| key(id, *rect)).collect(),
                &mut ledger,
            );
            let stale = cache.next_request(1, &ledger).unwrap();
            assert!(cache.next_request(1, &ledger).is_none());
            let wanted = grid
                .iter()
                .map(|rect| TileKey {
                    page: 1,
                    ..key(id, *rect)
                })
                .collect();
            cache.plan(wanted, &mut ledger);
            assert_eq!(cache.pending(1), Some(&stale));
            assert_eq!(cache.delivered(1, true, &mut ledger), Delivery::Stale);
            while let Some(key) = cache.next_request(2, &ledger) {
                assert_eq!(request(&key, 2).page, 1);
                assert_eq!(
                    cache.delivered(2, true, &mut ledger),
                    Delivery::Ready(key.clone())
                );
                cache.uploaded(&key, (), &mut ledger);
                cache.painted(&key, &mut ledger);
            }
            assert!(cache.at_rest());
            cache.close(&mut ledger);
            cache.frame_painted(&mut ledger);
            cache.frame_painted(&mut ledger);
            assert!(ledger.is_empty());
        }
        // Until its reply the old page still owns one CPU tile. It was
        // never painted, so only the new page is charged to the GPU.
        // Every tile is charged with its one-pixel upload border.
        let bordered = |rect: &[u32; 4]| u64::from(rect[2] + 2) * u64::from(rect[3] + 2) * 4;
        let page: u64 = tiles::grid(2079, 1606, [0, 0, 2079, 1606], 512)
            .iter()
            .map(bordered)
            .sum();
        assert_eq!(ledger.peak(), (page + 514 * 514 * 4, page));
    }

    #[test]
    fn cropped_djvu_request_shifts_rect_across_rotations() {
        let (mut view, pages) = book();
        let full = pages[0]; // 612 x 792 at 72 dpi (user_unit = 1.0)
        // Crop off left=60, bottom=80, right=40, top=100 in PDF coords.
        let display = PageBox {
            view_box: [60.0, 80.0, 572.0, 692.0],
            ..full
        };
        let scale = 2.0_f64;
        // Expected (full_w, full_h, dx, dy) at scale = 2.0 for each rotation.
        let cases = [
            (0u16, 1224u32, 1584u32, 120u32, 200u32),
            (90, 1584, 1224, 160, 120),
            (180, 1224, 1584, 80, 160),
            (270, 1584, 1224, 200, 80),
        ];
        for (rotation, exp_w, exp_h, exp_dx, exp_dy) in cases {
            let mut k = key(1, [10, 20, 100, 120]);
            k.page = 1;
            k.crop = 0x1234;
            k.rotation = rotation;
            k.scale = scale.to_bits();
            let req = request_for_page(&k, full, display, 9);
            assert_eq!((req.width, req.height), (exp_w, exp_h), "rot={rotation}");
            assert_eq!(
                req.rect,
                [exp_dx + 10, exp_dy + 20, 100, 120],
                "rot={rotation}"
            );
            let mut tile = DjvuTile {
                generation: 9,
                rect: req.rect,
                present: true,
                counters: DjvuCounters {
                    epoch: 2,
                    ..Default::default()
                },
                pixels: vec![255; (100 * 120 * 4) as usize],
            };
            view.accept(Some(&k), &tile)
                .expect("cropped DjVu tile with matching dimensions is accepted");
            tile.rect[2] = 99;
            assert!(
                view.accept(Some(&k), &tile).is_err(),
                "mismatched cropped tile width must be rejected"
            );
        }
    }
}
