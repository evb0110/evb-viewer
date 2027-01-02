//! The page-identity delta of one page operation (M18, section 9.2 "Mapping"; Electron's
//! `IPageIdentityDelta` in `pageIdentityDelta.ts`): for each page of the result, the page it was
//! before, or none for an inserted page. Pages are zero-based here; the one-based page lists of the
//! engine are translated where a request is built (`pilot_edit::pages`).
//!
//! D28: Electron switches to compact ranges above 4,096 pages. One `u32` per page stays small even for
//! the 21,601-page document it was written for, so the native map has one form.
use std::collections::BTreeSet;

/// Where one page of the result came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// The zero-based page of the document before the operation.
    From(u32),
    /// A page the operation added.
    Inserted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageMap {
    previous: u32,
    pages: Vec<Slot>,
    /// Zero-based result pages whose geometry changed in place (rotation, crop): the same page, drawn anew.
    /// Of a page split in two, both halves.
    touched: Vec<u32>,
    /// A page before and a result page that share content without being the same page, in order: a page
    /// cut in two and its added half, or that half and the page it is part of again.
    shared: Vec<(u32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    /// A page outside the document, or listed twice.
    Page,
    /// The operation would leave the document without pages.
    Empty,
    /// The order is not a permutation of every page.
    Order,
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Page => "a page outside the document or listed twice",
            Self::Empty => "Cannot delete all pages from the document",
            Self::Order => "the new order is not a permutation of the pages",
        })
    }
}

/// `pages` sorted, each below `count` and listed once, and at least one.
fn sorted(count: u32, pages: &[u32]) -> Result<Vec<u32>, MapError> {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.is_empty() || sorted.len() != pages.len() || sorted.last() >= Some(&count) {
        return Err(MapError::Page);
    }
    Ok(sorted)
}

impl PageMap {
    pub fn identity(count: u32) -> Self {
        Self {
            previous: count,
            pages: (0..count).map(Slot::From).collect(),
            touched: Vec::new(),
            shared: Vec::new(),
        }
    }

    /// Rotation, crop and crop removal: every page stays where it is; `pages` are drawn anew.
    pub fn touch(count: u32, pages: &[u32]) -> Result<Self, MapError> {
        Ok(Self {
            touched: sorted(count, pages)?,
            ..Self::identity(count)
        })
    }

    /// `createDeleteIdentityDelta`.
    pub fn delete(count: u32, pages: &[u32]) -> Result<Self, MapError> {
        let deleted = sorted(count, pages)?;
        if deleted.len() == count as usize {
            return Err(MapError::Empty);
        }
        Ok(Self {
            previous: count,
            pages: (0..count)
                .filter(|page| deleted.binary_search(page).is_err())
                .map(Slot::From)
                .collect(),
            touched: Vec::new(),
            shared: Vec::new(),
        })
    }

    /// `createReorderIdentityDelta`: `order[i]` is the page that becomes page `i`.
    pub fn reorder(order: &[u32]) -> Result<Self, MapError> {
        let count = u32::try_from(order.len()).map_err(|_| MapError::Order)?;
        let mut seen = vec![false; order.len()];
        for &page in order {
            let slot = seen.get_mut(page as usize).ok_or(MapError::Order)?;
            if std::mem::replace(slot, true) {
                return Err(MapError::Order);
            }
        }
        Ok(Self {
            previous: count,
            pages: order.iter().copied().map(Slot::From).collect(),
            touched: Vec::new(),
            shared: Vec::new(),
        })
    }

    /// `createPageMoveRangesIdentityDelta`: the `pages` move together, in their order, into the slot
    /// before original page `insert_at` (`count` for the end).
    pub fn move_pages(count: u32, pages: &[u32], insert_at: u32) -> Result<Self, MapError> {
        let moved = sorted(count, pages)?;
        if insert_at > count {
            return Err(MapError::Page);
        }
        let rest = |range: std::ops::Range<u32>| {
            range
                .filter(|page| moved.binary_search(page).is_err())
                .collect::<Vec<_>>()
        };
        let order: Vec<u32> = rest(0..insert_at)
            .into_iter()
            .chain(moved.iter().copied())
            .chain(rest(insert_at..count))
            .collect();
        Self::reorder(&order)
    }

    /// `createInsertIdentityDelta`: `inserted` new pages after the first `after` pages.
    pub fn insert(count: u32, after: u32, inserted: u32) -> Result<Self, MapError> {
        if after > count || inserted == 0 {
            return Err(MapError::Page);
        }
        let pages = (0..after)
            .map(Slot::From)
            .chain((0..inserted).map(|_| Slot::Inserted))
            .chain((after..count).map(Slot::From))
            .collect();
        Ok(Self {
            previous: count,
            pages,
            touched: Vec::new(),
            shared: Vec::new(),
        })
    }

    /// Each of `pages` becomes two: the page itself, cut to its first half, and an added page after it.
    pub fn split(count: u32, pages: &[u32]) -> Result<Self, MapError> {
        let split = sorted(count, pages)?;
        let mut map = Self::identity(count);
        map.pages.clear();
        for page in 0..count {
            let at = map.pages.len() as u32;
            map.pages.push(Slot::From(page));
            if split.binary_search(&page).is_ok() {
                map.pages.push(Slot::Inserted);
                map.touched.extend([at, at + 1]);
                map.shared.push((page, at + 1));
            }
        }
        Ok(map)
    }

    pub fn previous_count(&self) -> u32 {
        self.previous
    }

    /// Pages of the original document absent from the result. Each source occurs at most once.
    pub fn removed_count(&self) -> u32 {
        self.previous
            - self
                .pages
                .iter()
                .filter(|slot| matches!(slot, Slot::From(_)))
                .count() as u32
    }

    /// The one-based pages of the result that are not a page of before as it was: added, or drawn
    /// anew in place.
    pub fn not_as_before(&self) -> Vec<u32> {
        (0u32..)
            .zip(&self.pages)
            .filter(|(page, slot)| matches!(slot, Slot::Inserted) || self.redrawn(*page))
            .map(|(page, _)| page + 1)
            .collect()
    }

    pub fn next_count(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Whether zero-based result page `page` was turned, cropped or resized in place.
    pub fn redrawn(&self, page: u32) -> bool {
        self.touched.binary_search(&page).is_ok()
    }

    /// Where each page of the result came from.
    pub fn slots(&self) -> &[Slot] {
        &self.pages
    }

    /// Where the one-based `pages` are now: of a page split in two, both halves, and of either half
    /// the page they are again.
    pub fn follow(&self, pages: &BTreeSet<u32>) -> BTreeSet<u32> {
        let mut now: BTreeSet<u32> = (1..)
            .zip(&self.pages)
            .filter(|(_, slot)| matches!(slot, Slot::From(old) if pages.contains(&(old + 1))))
            .map(|(page, _)| page)
            .collect();
        let shared = self.shared.iter();
        now.extend(shared.filter_map(|(old, new)| pages.contains(&(old + 1)).then_some(new + 1)));
        now
    }

    /// The zero-based page `page` became, or none when the operation removed it.
    pub fn map(&self, page: u32) -> Option<u32> {
        self.pages
            .iter()
            .position(|slot| *slot == Slot::From(page))
            .map(|index| index as u32)
    }

    /// The zero-based page that shows what `page` showed: itself, else the first that has part of it.
    pub fn shown_on(&self, page: u32) -> Option<u32> {
        self.map(page)
            .or_else(|| self.sharing(page).next().map(|(_, new)| *new))
    }

    /// The pairs of `shared` for zero-based `page` of the document before.
    fn sharing(&self, page: u32) -> impl Iterator<Item = &(u32, u32)> {
        let from = self.shared.partition_point(|(old, _)| *old < page);
        let pairs = self.shared[from..].iter();
        pairs.take_while(move |(old, _)| *old == page)
    }

    /// Where a reader on `page` goes: the page that shows it, else the first surviving page after it,
    /// else the last page (Electron's `mapHistoryPage` clamps a removed page the same way).
    pub fn locate(&self, page: u32) -> u32 {
        self.shown_on(page)
            .or_else(|| (page..self.previous).find_map(|candidate| self.map(candidate)))
            .or_else(|| (0..page).rev().find_map(|candidate| self.map(candidate)))
            .unwrap_or(0)
            .min(self.next_count().saturating_sub(1))
    }

    /// The result pages whose pixels or text may differ from the page they came from.
    #[cfg(test)]
    pub fn changed(&self) -> impl Iterator<Item = u32> + '_ {
        self.pages
            .iter()
            .enumerate()
            .filter(|(index, slot)| {
                !matches!(slot, Slot::From(page) if *page == *index as u32)
                    || self.redrawn(*index as u32)
            })
            .map(|(index, _)| index as u32)
    }

    /// `invertPageIdentityDelta`: the map Undo applies. A page the operation removed comes back as a
    /// page with no source in the result.
    pub fn invert(&self) -> Self {
        let mut pages = vec![Slot::Inserted; self.previous as usize];
        for (index, slot) in self.pages.iter().enumerate() {
            if let Slot::From(page) = slot {
                pages[*page as usize] = Slot::From(index as u32);
            }
        }
        let mut touched: Vec<u32> = self
            .touched
            .iter()
            .filter_map(|&page| match self.pages[page as usize] {
                Slot::From(source) => Some(source),
                Slot::Inserted => None,
            })
            .chain(self.shared.iter().map(|(old, _)| *old))
            .collect();
        touched.sort_unstable();
        touched.dedup();
        let mut shared: Vec<_> = self.shared.iter().map(|(old, new)| (*new, *old)).collect();
        shared.sort_unstable();
        Self {
            previous: self.next_count(),
            pages,
            touched,
            shared,
        }
    }

    /// `self` then `next`, as one map.
    pub fn then(&self, next: &Self) -> Self {
        let pages: Vec<_> = next
            .pages
            .iter()
            .map(|slot| match slot {
                Slot::From(page) => self
                    .pages
                    .get(*page as usize)
                    .copied()
                    .unwrap_or(Slot::Inserted),
                Slot::Inserted => Slot::Inserted,
            })
            .collect();
        // Looked up for every page of a long book, so not one by one through `map`.
        let mut places = vec![None; next.previous as usize];
        for (new, slot) in (0..).zip(&next.pages) {
            if let Slot::From(page) = slot {
                places[*page as usize] = Some(new);
            }
        }
        let place = |page: u32| places.get(page as usize).copied().flatten();
        let mut touched: Vec<u32> = self
            .touched
            .iter()
            .filter_map(|&page| place(page))
            .chain(next.touched.iter().copied())
            .collect();
        touched.sort_unstable();
        touched.dedup();
        let mut shared = Vec::new();
        for (old, between) in &self.shared {
            shared.extend(place(*between).map(|new| (*old, new)));
            shared.extend(next.sharing(*between).map(|(_, new)| (*old, *new)));
        }
        for (between, new) in &next.shared {
            if let Some(Slot::From(old)) = self.pages.get(*between as usize) {
                shared.push((*old, *new));
            }
        }
        shared.retain(|(old, new)| pages[*new as usize] != Slot::From(*old));
        shared.sort_unstable();
        shared.dedup();
        Self {
            previous: self.previous,
            pages,
            touched,
            shared,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(map: &PageMap) -> Vec<Option<u32>> {
        map.slots()
            .iter()
            .map(|slot| match slot {
                Slot::From(page) => Some(*page),
                Slot::Inserted => None,
            })
            .collect()
    }

    #[test]
    fn delete_keeps_the_rest_in_order_and_refuses_an_empty_document() {
        let map = PageMap::delete(5, &[3, 1]).unwrap();
        assert_eq!(sources(&map), [Some(0), Some(2), Some(4)]);
        assert_eq!(map.map(1), None);
        assert_eq!(map.map(4), Some(2));
        // A removed page sends the reader to the next survivor, the last page past the end.
        assert_eq!(map.locate(1), 1);
        assert_eq!(map.locate(3), 2);
        assert_eq!(PageMap::delete(3, &[0, 1, 2]), Err(MapError::Empty));
        assert_eq!(PageMap::delete(3, &[1, 1]), Err(MapError::Page));
        assert_eq!(PageMap::delete(3, &[3]), Err(MapError::Page));
        assert_eq!(PageMap::delete(3, &[]), Err(MapError::Page));
        assert_eq!(PageMap::delete(4, &[2, 3]).unwrap().locate(3), 1);
    }

    #[test]
    fn a_move_lands_the_pages_in_the_original_slot() {
        // Pages 1 and 2 (zero-based) before original page 5 of 6: 0 3 4 1 2 5.
        let map = PageMap::move_pages(6, &[2, 1], 5).unwrap();
        assert_eq!(
            sources(&map),
            [Some(0), Some(3), Some(4), Some(1), Some(2), Some(5)]
        );
        // To the front and to the end.
        assert_eq!(
            sources(&PageMap::move_pages(3, &[2], 0).unwrap()),
            [Some(2), Some(0), Some(1)]
        );
        assert_eq!(
            sources(&PageMap::move_pages(3, &[0], 3).unwrap()),
            [Some(1), Some(2), Some(0)]
        );
        // Onto its own slot: unchanged.
        assert_eq!(
            PageMap::move_pages(3, &[1], 1).unwrap(),
            PageMap::identity(3)
        );
        assert_eq!(PageMap::move_pages(3, &[1], 4), Err(MapError::Page));
    }

    #[test]
    fn reorder_takes_only_a_permutation() {
        assert_eq!(
            sources(&PageMap::reorder(&[2, 0, 1]).unwrap()),
            [Some(2), Some(0), Some(1)]
        );
        assert_eq!(PageMap::reorder(&[0, 0, 1]), Err(MapError::Order));
        assert_eq!(PageMap::reorder(&[0, 3, 1]), Err(MapError::Order));
    }

    #[test]
    fn insert_and_its_inverse() {
        let map = PageMap::insert(3, 1, 2).unwrap();
        assert_eq!(sources(&map), [Some(0), None, None, Some(1), Some(2)]);
        assert_eq!(map.changed().collect::<Vec<_>>(), [1, 2, 3, 4]);
        let undo = map.invert();
        assert_eq!(sources(&undo), [Some(0), Some(3), Some(4)]);
        assert_eq!(undo.map(1), None);
        assert_eq!(undo.locate(2), 1);
        assert_eq!(PageMap::insert(3, 4, 1), Err(MapError::Page));
        // At the very front and the very end.
        assert_eq!(
            sources(&PageMap::insert(2, 0, 1).unwrap()),
            [None, Some(0), Some(1)]
        );
        assert_eq!(
            sources(&PageMap::insert(2, 2, 1).unwrap()),
            [Some(0), Some(1), None]
        );
    }

    #[test]
    fn the_inverse_of_a_delete_brings_the_pages_back_and_composition_cancels() {
        let map = PageMap::delete(4, &[1]).unwrap();
        let undo = map.invert();
        assert_eq!(sources(&undo), [Some(0), None, Some(1), Some(2)]);
        let reorder = PageMap::reorder(&[2, 0, 1]).unwrap();
        assert_eq!(reorder.then(&reorder.invert()), PageMap::identity(3));
    }

    #[test]
    fn touched_pages_stay_in_place_and_are_redrawn() {
        let map = PageMap::touch(3, &[2, 0]).unwrap();
        assert_eq!(sources(&map), [Some(0), Some(1), Some(2)]);
        assert_eq!(map.changed().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(map.invert().changed().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(PageMap::touch(3, &[3]), Err(MapError::Page));
        // Seen from before a turn of the last two pages, a move to the front and a deletion.
        let map = map
            .then(&PageMap::reorder(&[2, 0, 1]).unwrap())
            .then(&PageMap::delete(3, &[2]).unwrap());
        assert_eq!(sources(&map.invert()), [Some(1), None, Some(0)]);
        assert_eq!(map.invert().not_as_before(), [1, 2, 3]);
    }

    #[test]
    fn halves_and_their_page_follow_each_other_through_undo_and_later_changes() {
        // Pages 3 and 5 of 6 are cut: 1 2 3a 3b 4 5a 5b 6.
        let split = PageMap::split(6, &[2, 4]).unwrap();
        let undo = split.invert();
        let places = |map: &PageMap| {
            (0..map.previous_count())
                .map(|page| map.locate(page))
                .collect::<Vec<_>>()
        };
        assert_eq!(places(&undo), [0, 1, 2, 2, 3, 4, 4, 5]);
        assert_eq!(undo.invert(), split);
        assert_eq!(undo.map(3), None, "a half is not the whole page");
        let follow = |map: &PageMap, pages: &[u32]| {
            let pages = map.follow(&pages.iter().copied().collect());
            pages.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(follow(&split, &[3, 4]), [3, 4, 5]);
        assert_eq!(follow(&undo, &[4, 8]), [3, 6]);
        // A page apart from its half, in front of it or after an added one, is still found.
        let moved = PageMap::move_pages(8, &[3], 0).unwrap();
        assert_eq!(follow(&split.then(&moved), &[3]), [1, 4]);
        let added = PageMap::insert(6, 2, 1).unwrap();
        assert_eq!(places(&undo.then(&added)), [0, 1, 3, 3, 4, 5, 5, 6]);
        let before = PageMap::insert(6, 0, 1).unwrap().invert();
        assert_eq!(follow(&before.then(&split), &[4, 7]), [3, 4, 8]);
        // A turned page with a turned blank page behind it is not a cut page.
        let blank = PageMap::insert(2, 1, 1).unwrap();
        let turned = blank.then(&PageMap::touch(3, &[0, 1]).unwrap());
        assert_eq!(follow(&turned, &[1]), [1]);
    }

    #[test]
    fn changes_as_one_map_follow_pages_as_they_do_one_by_one() {
        // Page 2 of 3 is cut: 1 2a 2b 3. Then a change of those four.
        let split = PageMap::split(3, &[1]).unwrap();
        let first_gone = PageMap::delete(4, &[1]).unwrap();
        let first_gone_rest_moved = first_gone.then(&PageMap::move_pages(3, &[1], 0).unwrap());
        for (next, left) in [
            (&first_gone, 2),
            (&PageMap::delete(4, &[2]).unwrap(), 2),
            (&first_gone_rest_moved, 1),
        ] {
            let both = split.then(next);
            assert_eq!(both.follow(&BTreeSet::from([2])), BTreeSet::from([left]));
        }
        assert_eq!(
            split.then(&first_gone).map(1),
            None,
            "a half is not the page"
        );
        assert_eq!(split.then(&first_gone).locate(1), 1);
        let again = [&[1][..], &[2], &[1, 2]].map(|cut| PageMap::split(4, cut).unwrap());
        for next in [&first_gone, &first_gone_rest_moved, &split.invert()]
            .into_iter()
            .chain(&again)
        {
            for (one, two) in [
                (split.clone(), next.clone()),
                (next.invert(), split.invert()),
                (split.invert(), split.clone()),
            ] {
                let both = one.then(&two);
                for page in 1..=one.previous_count() {
                    let page = BTreeSet::from([page]);
                    assert_eq!(
                        both.follow(&page),
                        two.follow(&one.follow(&page)),
                        "{both:?}"
                    );
                }
                assert_eq!(
                    both.invert().shared,
                    two.invert().then(&one.invert()).shared
                );
            }
        }
    }
}
