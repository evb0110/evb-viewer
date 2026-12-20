//! DjVu geometry and the rectangle protocol for the shared viewport.
use crate::{
    engine::{DjvuCounters, DjvuDocument, DjvuPageSize, DjvuTile, Error},
    layout::PageBox,
    session::DjvuTileRequest,
    tiles::TileKey,
};
use std::collections::BTreeSet;

#[derive(Clone)]
pub struct Djvu {
    pub counters: DjvuCounters,
    unavailable: BTreeSet<u32>,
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
            .ok_or_else(|| Error::new("djvu", "no readable pages"))?;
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
        Ok((
            Self {
                counters: DjvuCounters {
                    epoch: document.epoch,
                    ..Default::default()
                },
                unavailable,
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
        if tile.counters.epoch != self.counters.epoch
            || pending.is_none_or(|key| key.rect != tile.rect)
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout::pixel_grid,
        ledger::{Ledger, Policy},
        tiles::{self, Delivery, Tiles},
    };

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
                }),
                None,
                Some(DjvuPageSize {
                    width: 2550,
                    height: 3300,
                    dpi: 300,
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
                cache.uploaded(&key, ());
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
        let page = 2079 * 1606 * 4;
        assert_eq!(ledger.peak(), (page + 512 * 512 * 4, page));
    }
}
