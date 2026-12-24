//! DjVu geometry and the rectangle protocol for the shared viewport.
//!
//! Search matches (M16) are painted from the page's text zones, as
//! Electron's `addDjvuMatchGeometry` does: the zones whose span in the page's
//! search text meets the match. They are read through the view session only
//! for placed pages with a match in the current result window.

/// Highlight quads of one match in upright page pixels.
pub type Quads = Arc<[[f64; 8]]>;

/// One page's text zones, and the highlight boxes already worked out from them.
struct PageZones {
    text: Vec<u16>,
    /// The page's size and each zone's span and box, in raw image pixels.
    size: (f64, f64),
    zones: Vec<((usize, usize), [f64; 4])>,
    /// Quads in upright pixels by match span.
    quads: Mutex<HashMap<(usize, usize), Quads>>,
}
use crate::{
    engine::{DjvuCounters, DjvuDocument, DjvuPageSize, DjvuTile, Error},
    layout::PageBox,
    session::DjvuTileRequest,
    tiles::TileKey,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

#[derive(Clone)]
pub struct Djvu {
    /// Names, resolved paths and identities as opened. Export never grants new siblings.
    pub components: Arc<[(crate::engine::ComponentGrant, String)]>,
    pub counters: DjvuCounters,
    unavailable: BTreeSet<u32>,
    /// Text zones of pages with matches in view; `None` when unreadable.
    zones: BTreeMap<u32, Option<Arc<PageZones>>>,
    /// Pages whose raw pixels are turned to show upright, by degrees.
    turns: BTreeMap<u32, u16>,
    /// The zone read in flight: its generation and page.
    reading: Option<(u64, u32)>,
    /// Normalized read-only outline entries from `{"op": "outline"}` (SB-B3); `None` when unavailable.
    pub outline: Option<Arc<Vec<Value>>>,
    /// Representative source DPI of the opened DjVu pages (for DjVu Convert dialog).
    pub source_dpi: Option<u32>,
    /// Where this frame placed each page, for painting matches.
    pub places: BTreeMap<u32, crate::selection::layer::Placement>,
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
                zones: BTreeMap::new(),
                turns,
                reading: None,
                outline: Some(Arc::default()),
                source_dpi,
                places: BTreeMap::new(),
            },
            pages,
        ))
    }

    pub fn reading(&self) -> bool {
        self.reading.is_some()
    }

    /// The next zone read for `wanted` pages; zones of other pages go.
    pub fn zone_request(&mut self, generation: u64, wanted: &BTreeSet<u32>) -> Option<Value> {
        if self.reading.is_some() {
            return None;
        }
        self.zones.retain(|page, _| wanted.contains(page));
        let page = *wanted
            .iter()
            .find(|page| !self.zones.contains_key(page) && !self.unavailable.contains(page))?;
        self.reading = Some((generation, page));
        Some(json!({"op": "page-text", "pageNumber": page, "includeZones": true}))
    }

    /// A zone reply, or `None` for a refused read. Stale replies are dropped.
    pub fn receive_zones(&mut self, generation: u64, value: Option<&Value>) {
        let Some((sent, page)) = self.reading.take() else {
            return;
        };
        if sent == generation {
            let zones = value.map(|value| {
                let read = crate::search::djvu_zones(value);
                Arc::new(PageZones {
                    text: read.text.encode_utf16().collect(),
                    size: read.size,
                    zones: read.zones,
                    quads: Default::default(),
                })
            });
            self.zones.insert(page, zones);
        }
    }

    /// Whether this page's zones have arrived (or cannot be read).
    pub fn settled(&self, page: u32) -> bool {
        self.zones.contains_key(&page) || self.unavailable.contains(&page)
    }

    /// A match's quads in the page's upright pixels (y up), when the page
    /// reads as the index read it. Zones lie in raw, unturned pixels. The
    /// boxes of a span are worked out once for as long as the zones are held.
    pub fn mark_quads(
        &self,
        page: u32,
        (start, end): (usize, usize),
        matched: &str,
        upright: (f64, f64),
    ) -> Option<Quads> {
        let zones = self.zones.get(&page)?.as_ref()?;
        let turn = self.turns.get(&page).copied().unwrap_or(0);
        let (width, height) = zones.size;
        let turned = if turn % 180 == 0 {
            (width, height)
        } else {
            (height, width)
        };
        if turned != upright
            || !matched
                .encode_utf16()
                .eq(zones.text.get(start..end)?.iter().copied())
        {
            return None;
        }
        let quads = zones
            .quads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((start, end))
            .or_insert_with(|| {
                zones
                    .zones
                    .iter()
                    .filter(|((s, e), _)| *s < end && start < *e)
                    .filter_map(|(_, [x0, y0, x1, y1])| {
                        let (l, r) = (x0.clamp(0.0, width), x1.clamp(0.0, width));
                        let (b, t) = (y0.clamp(0.0, height), y1.clamp(0.0, height));
                        if r <= l || t <= b {
                            return None;
                        }
                        let [l, b, r, t] = match turn {
                            90 => [height - t, l, height - b, r],
                            180 => [width - r, height - t, width - l, height - b],
                            270 => [b, width - r, t, width - l],
                            _ => [l, b, r, t],
                        };
                        Some([l, t, r, t, l, b, r, b])
                    })
                    .collect()
            })
            .clone();
        (!quads.is_empty()).then_some(quads)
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

    /// M16: the P06 page's one word zone paints where the zone lies, and a
    /// page whose text root does not match its upright size is left alone.
    #[test]
    fn a_match_paints_the_zones_its_span_meets() {
        let (mut view, _) = book();
        let wanted = BTreeSet::from([1]);
        assert_eq!(
            view.zone_request(7, &wanted),
            Some(json!({"op": "page-text", "pageNumber": 1, "includeZones": true}))
        );
        assert!(view.reading() && view.zone_request(8, &wanted).is_none());
        let value = json!({"text": "djvuwin", "pageWidth": 640, "pageHeight": 480, "zones": [
            {"type": "word", "lineId": 0, "text": "djvuwin", "xmin": 0, "ymin": 0, "xmax": 200, "ymax": 30}
        ]});
        view.receive_zones(7, Some(&value));
        assert!(!view.reading());
        assert_eq!(
            view.mark_quads(1, (0, 7), "djvuwin", (640.0, 480.0))
                .as_deref(),
            Some(&[[0.0, 30.0, 200.0, 30.0, 0.0, 0.0, 200.0, 0.0]][..])
        );
        assert_eq!(view.mark_quads(1, (0, 7), "djvuwim", (640.0, 480.0)), None);
        assert_eq!(view.mark_quads(1, (0, 7), "djvuwin", (480.0, 640.0)), None);
        // Zones of pages no longer wanted are dropped at the next request.
        assert!(view.zone_request(9, &BTreeSet::new()).is_none());
        assert_eq!(view.mark_quads(1, (0, 7), "djvuwin", (640.0, 480.0)), None);
    }

    /// The boxes lie on the ink of `search-marker.djvu` as measured for each
    /// orientation: 300x140 raw pixels, the word at (45, 94)-(105, 116).
    #[test]
    fn a_match_on_a_turned_page_paints_over_its_word() {
        let value = json!({"text": "MARKER", "pageWidth": 300, "pageHeight": 140, "zones": [
            {"type": "word", "lineId": 0, "text": "MARKER", "xmin": 45, "ymin": 94, "xmax": 105, "ymax": 116}
        ]});
        for (rotation, upright, [l, b, r, t]) in [
            (0, (300, 140), [45., 94., 105., 116.]),
            (90, (140, 300), [24., 45., 46., 105.]),
            (180, (300, 140), [195., 24., 255., 46.]),
            (270, (140, 300), [94., 195., 116., 255.]),
        ] {
            let (mut view, _) = Djvu::new(DjvuDocument {
                epoch: 1,
                page_count: 1,
                doc_type: "single".into(),
                pages: vec![Some(DjvuPageSize {
                    width: upright.0,
                    height: upright.1,
                    dpi: 300,
                    rotation,
                })],
            })
            .unwrap();
            view.zone_request(1, &BTreeSet::from([1])).unwrap();
            view.receive_zones(1, Some(&value));
            let size = (f64::from(upright.0), f64::from(upright.1));
            let quads = view.mark_quads(1, (0, 6), "MARKER", size);
            assert_eq!(
                quads.as_deref(),
                Some(&[[l, t, r, t, l, b, r, b]][..]),
                "{rotation}"
            );
            // A repaint reuses the boxes.
            let again = view.mark_quads(1, (0, 6), "MARKER", size);
            assert!(Arc::ptr_eq(&quads.unwrap(), &again.unwrap()));
        }
    }
}
