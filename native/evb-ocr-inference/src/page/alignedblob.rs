// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/alignedblob.cpp, src/textord/alignedblob.h
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! alignedblob.h/.cpp port: AlignedBlobParams and AlignedBlob (finding TabVectors from vertically
//! aligned blob edges). Used by both the line finder (linefind) and the tab finder (TabFind).
//!
//! AlignedBlob is a BlobGrid: `grid` holds blob ids (`Heap::bb[id]`). Debugging
//! (`WithinTestRegion`, textord_debug_tabfind = 0) is always off.
#![allow(dead_code)]

use super::bbgrid::{BBGrid, GridSearch};
use super::blobbox::{BlobNBox, TabType};
use super::elist::{ListId, NIL};
use super::geom::ICoord;
use super::tabvector::{TabAlignment, TabVectors, w16};

const K_ALIGNED_FRACTION: f64 = 0.03125;
const K_RAGGED_FRACTION: f64 = 2.5;
const K_ALIGNED_GAP_FRACTION: f64 = 0.75;
const K_RAGGED_GAP_FRACTION: f64 = 1.0;
const K_VLINE_ALIGNMENT: i32 = 3;
const K_VLINE_GUTTER: i32 = 1;
const K_VLINE_SEARCH_SIZE: i32 = 150;
const K_MIN_RAGGED_TABS: i32 = 5;
const K_MIN_ALIGNED_TABS: i32 = 4;
const K_VLINE_MIN_LENGTH: i32 = 300;
const K_MIN_TAB_GRADIENT: f64 = 4.0;
const K_MAX_SKEW_FACTOR: i32 = 15;

/// `AlignedBlobParams`
#[derive(Clone, Copy, Debug)]
pub struct AlignedBlobParams {
    pub gutter_fraction: f64,
    pub right_tab: bool,
    pub ragged: bool,
    pub alignment: TabAlignment,
    pub confirmed_type: TabType,
    pub max_v_gap: i32,
    pub min_gutter: i32,
    pub l_align_tolerance: i32,
    pub r_align_tolerance: i32,
    pub min_points: i32,
    pub min_length: i32,
    pub vertical: ICoord,
}

impl AlignedBlobParams {
    /// Constructor for tab (aligned / ragged) search.
    pub fn new_tab(
        vertical_x: i32,
        vertical_y: i32,
        height: i32,
        v_gap_multiple: i32,
        min_gutter_width: i32,
        resolution: i32,
        align0: TabAlignment,
    ) -> AlignedBlobParams {
        let right_tab = matches!(
            align0,
            TabAlignment::RightRagged | TabAlignment::RightAligned
        );
        let ragged = matches!(align0, TabAlignment::LeftRagged | TabAlignment::RightRagged);
        let mut p = AlignedBlobParams {
            gutter_fraction: 0.0,
            right_tab,
            ragged,
            alignment: align0,
            confirmed_type: TabType::Confirmed,
            max_v_gap: height * v_gap_multiple,
            min_gutter: 0,
            l_align_tolerance: 0,
            r_align_tolerance: 0,
            min_points: 0,
            min_length: 0,
            vertical: ICoord::default(),
        };
        let res = resolution as f64;
        if ragged {
            p.gutter_fraction = K_RAGGED_GAP_FRACTION;
            if align0 == TabAlignment::RightRagged {
                p.l_align_tolerance = (res * K_RAGGED_FRACTION + 0.5) as i32;
                p.r_align_tolerance = (res * K_ALIGNED_FRACTION + 0.5) as i32;
            } else {
                p.l_align_tolerance = (res * K_ALIGNED_FRACTION + 0.5) as i32;
                p.r_align_tolerance = (res * K_RAGGED_FRACTION + 0.5) as i32;
            }
            p.min_points = K_MIN_RAGGED_TABS;
        } else {
            p.gutter_fraction = K_ALIGNED_GAP_FRACTION;
            p.l_align_tolerance = (res * K_ALIGNED_FRACTION + 0.5) as i32;
            p.r_align_tolerance = (res * K_ALIGNED_FRACTION + 0.5) as i32;
            p.min_points = K_MIN_ALIGNED_TABS;
        }
        p.min_gutter = (height as f64 * p.gutter_fraction + 0.5) as i32;
        if p.min_gutter < min_gutter_width {
            p.min_gutter = min_gutter_width;
        }
        p.set_vertical(vertical_x, vertical_y);
        p
    }

    /// Constructor for vertical line search.
    pub fn new_vline(vertical_x: i32, vertical_y: i32, width: i32) -> AlignedBlobParams {
        let mut p = AlignedBlobParams {
            gutter_fraction: 0.0,
            right_tab: false,
            ragged: false,
            alignment: TabAlignment::Separator,
            confirmed_type: TabType::VLine,
            max_v_gap: K_VLINE_SEARCH_SIZE,
            min_gutter: K_VLINE_GUTTER,
            l_align_tolerance: K_VLINE_ALIGNMENT.max(width),
            r_align_tolerance: K_VLINE_ALIGNMENT.max(width),
            min_points: 1,
            min_length: K_VLINE_MIN_LENGTH,
            vertical: ICoord::default(),
        };
        p.set_vertical(vertical_x, vertical_y);
        p
    }

    /// `set_vertical`: fits into a 16-bit ICOORD.
    pub fn set_vertical(&mut self, vertical_x: i32, vertical_y: i32) {
        let mut factor = 1;
        if vertical_y > i16::MAX as i32 {
            factor = vertical_y / i16::MAX as i32 + 1;
        }
        self.vertical = ICoord::new(w16(vertical_x / factor), w16(vertical_y / factor));
    }
}

#[inline]
fn tab_rank(t: TabType) -> i32 {
    t as i32
}

/// `AlignedBlob` (BlobGrid)
#[derive(Clone, Debug, Default)]
pub struct AlignedBlob {
    pub grid: BBGrid,
}

impl AlignedBlob {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> AlignedBlob {
        AlignedBlob {
            grid: BBGrid::new(gridsize, bleft, tright),
        }
    }

    /// `WithinTestRegion`: always false because the debug level is 0.
    pub fn within_test_region(_detail_level: i32, _x: i32, _y: i32) -> bool {
        false
    }

    /// `FindVerticalAlignment`: id of the TabVector found (None if none).
    pub fn find_vertical_alignment(
        &self,
        tvs: &mut TabVectors,
        bb: &mut [BlobNBox],
        align_params: AlignedBlobParams,
        bbox: u32,
        vertical_x: &mut i32,
        vertical_y: &mut i32,
    ) -> Option<u32> {
        let good_points = tvs.new_box_list();
        let mut ext_start_y = 0;
        let mut ext_end_y = 0;
        let mut pt_count = self.align_tabs(
            tvs,
            bb,
            &align_params,
            false,
            bbox,
            good_points,
            &mut ext_end_y,
        );
        pt_count += self.align_tabs(
            tvs,
            bb,
            &align_params,
            true,
            bbox,
            good_points,
            &mut ext_start_y,
        );
        let items = tvs.bl.items(good_points);
        let last = bb[*items.last().unwrap() as usize].bx;
        let end_y = last.t;
        let end_x = if align_params.right_tab {
            last.r
        } else {
            last.l
        };
        let first = bb[items[0] as usize].bx;
        let start_x = if align_params.right_tab {
            first.r
        } else {
            first.l
        };
        let start_y = first.b;
        let at_least_2_crossings = items
            .iter()
            .map(|&b| bb[b as usize].line_crossings)
            .sum::<i32>()
            >= 2;
        if (pt_count >= align_params.min_points
            && end_y - start_y >= align_params.min_length
            && (align_params.ragged
                || (end_y - start_y) as f64 >= (end_x - start_x).abs() as f64 * K_MIN_TAB_GRADIENT))
            || at_least_2_crossings
        {
            let mut confirmed_points = 0;
            for &b in &items {
                let t = if align_params.right_tab {
                    bb[b as usize].right_tab_type
                } else {
                    bb[b as usize].left_tab_type
                };
                if t == align_params.confirmed_type {
                    confirmed_points += 1;
                }
            }
            if !align_params.ragged || confirmed_points + confirmed_points < pt_count {
                for &b in &items {
                    if align_params.right_tab {
                        bb[b as usize].right_tab_type = align_params.confirmed_type;
                    } else {
                        bb[b as usize].left_tab_type = align_params.confirmed_type;
                    }
                }
                let result = tvs.fit_vector(
                    bb,
                    align_params.alignment,
                    align_params.vertical,
                    ext_start_y,
                    ext_end_y,
                    good_points,
                    vertical_x,
                    vertical_y,
                );
                // C++: if FitVector returns nullptr, result->set_... crashes; here it returns None
                let r = result?;
                tvs.v[r as usize].intersects_other_lines = at_least_2_crossings;
                return Some(r);
            }
        }
        tvs.bl.clear(good_points);
        None
    }

    /// `AlignTabs`
    fn align_tabs(
        &self,
        tvs: &mut TabVectors,
        bb: &mut [BlobNBox],
        params: &AlignedBlobParams,
        top_to_bottom: bool,
        mut bbox: u32,
        good_points: ListId,
        end_y: &mut i32,
    ) -> i32 {
        let mut ptcount = 0;
        let mut it = tvs.bl.it(good_points);
        let bx = bb[bbox as usize].bx;
        let mut x_start = if params.right_tab { bx.r } else { bx.l };
        while bbox != NIL {
            let t = if params.right_tab {
                bb[bbox as usize].right_tab_type
            } else {
                bb[bbox as usize].left_tab_type
            };
            if ((t != TabType::None && t != TabType::MaybeRagged) || params.ragged)
                && (it.empty(&tvs.bl.l) || tvs.bl.it_data(&it) != bbox)
            {
                if top_to_bottom {
                    tvs.bl.add_before_then_move(&mut it, bbox);
                } else {
                    tvs.bl.add_after_then_move(&mut it, bbox);
                }
                ptcount += 1;
            }
            bbox = self.find_aligned_blob(bb, params, top_to_bottom, bbox, x_start, end_y);
            if bbox != NIL {
                let bx = bb[bbox as usize].bx;
                if !params.ragged {
                    x_start = if params.right_tab { bx.r } else { bx.l };
                }
            }
        }
        ptcount
    }

    /// `FindAlignedBlob`
    fn find_aligned_blob(
        &self,
        bb: &mut [BlobNBox],
        p: &AlignedBlobParams,
        top_to_bottom: bool,
        bbox: u32,
        x_start: i32,
        end_y: &mut i32,
    ) -> u32 {
        let bx = bb[bbox as usize].bx;
        let start_y = if top_to_bottom { bx.b } else { bx.t };
        let skew_tolerance = p.max_v_gap / K_MAX_SKEW_FACTOR;
        let mut x2 = (p.max_v_gap * p.vertical.x + p.vertical.y / 2) / p.vertical.y;
        if top_to_bottom {
            x2 = x_start - x2;
            *end_y = start_y - p.max_v_gap;
        } else {
            x2 += x_start;
            *end_y = start_y + p.max_v_gap;
        }
        let mut xmin = x_start.min(x2) - skew_tolerance;
        let mut xmax = x_start.max(x2) + skew_tolerance;
        if p.right_tab {
            xmax += p.min_gutter;
            xmin -= p.l_align_tolerance;
        } else {
            xmax += p.r_align_tolerance;
            xmin -= p.min_gutter;
        }
        let g = &self.grid;
        let mut vsearch = GridSearch::new();
        vsearch.start_vertical_search(g, xmin, xmax, start_y);
        let mut result = NIL;
        let mut backup_result = NIL;
        loop {
            let neighbour = vsearch.next_vertical_search(g, top_to_bottom);
            if neighbour == NIL {
                break;
            }
            if neighbour == bbox {
                continue;
            }
            let nbox = bb[neighbour as usize].bx;
            let n_y = (nbox.t + nbox.b) / 2;
            if (!top_to_bottom && n_y > start_y + p.max_v_gap)
                || (top_to_bottom && n_y < start_y - p.max_v_gap)
            {
                break;
            }
            if (n_y < start_y) != top_to_bottom || nbox.y_overlap(&bx) {
                continue;
            }
            if result != NIL && bb[result as usize].bx.y_gap(&nbox) > g.gridsize() {
                return result;
            }
            if backup_result != NIL
                && p.ragged
                && result == NIL
                && bb[backup_result as usize].bx.y_gap(&nbox) > g.gridsize()
            {
                return backup_result;
            }
            let x_at_n_y = x_start + (n_y - start_y) * p.vertical.x / p.vertical.y;
            let nb = &bb[neighbour as usize];
            if x_at_n_y < nb.left_crossing_rule || x_at_n_y > nb.right_crossing_rule {
                continue;
            }
            let n_left = nbox.l;
            let n_right = nbox.r;
            let n_x = if p.right_tab { n_right } else { n_left };
            if p.right_tab
                && n_left < x_at_n_y + p.min_gutter
                && n_right > x_at_n_y + p.r_align_tolerance
                && (p.ragged
                    || (n_left as f64) < x_at_n_y as f64 + p.gutter_fraction * nbox.height() as f64)
            {
                if tab_rank(bb[bbox as usize].right_tab_type) >= tab_rank(TabType::MaybeAligned) {
                    bb[bbox as usize].right_tab_type = TabType::Deleted;
                }
                *end_y = if top_to_bottom { nbox.t } else { nbox.b };
                return NIL;
            }
            if !p.right_tab
                && n_left < x_at_n_y - p.l_align_tolerance
                && n_right > x_at_n_y - p.min_gutter
                && (p.ragged
                    || (n_right as f64)
                        > x_at_n_y as f64 - p.gutter_fraction * nbox.height() as f64)
            {
                if tab_rank(bb[bbox as usize].left_tab_type) >= tab_rank(TabType::MaybeAligned) {
                    bb[bbox as usize].left_tab_type = TabType::Deleted;
                }
                *end_y = if top_to_bottom { nbox.t } else { nbox.b };
                return NIL;
            }
            let nb = &bb[neighbour as usize];
            if (p.right_tab && nb.leader_on_right) || (!p.right_tab && nb.leader_on_left) {
                continue;
            }
            if n_x <= x_at_n_y + p.r_align_tolerance && n_x >= x_at_n_y - p.l_align_tolerance {
                let n_type = if p.right_tab {
                    nb.right_tab_type
                } else {
                    nb.left_tab_type
                };
                if n_type != TabType::None && (p.ragged || n_type != TabType::MaybeRagged) {
                    if result == NIL {
                        result = neighbour;
                    } else {
                        let old_box = bb[result as usize].bx;
                        let mut x_diff = if p.right_tab { old_box.r } else { old_box.l };
                        x_diff -= x_at_n_y;
                        let mut y_diff = (old_box.t + old_box.b) / 2 - start_y;
                        let old_dist = x_diff * x_diff + y_diff * y_diff;
                        x_diff = n_x - x_at_n_y;
                        y_diff = n_y - start_y;
                        let new_dist = x_diff * x_diff + y_diff * y_diff;
                        if new_dist < old_dist {
                            result = neighbour;
                        }
                    }
                } else if backup_result == NIL {
                    backup_result = neighbour;
                } else {
                    let backup_box = bb[backup_result as usize].bx;
                    if (p.right_tab && backup_box.r < nbox.r)
                        || (!p.right_tab && backup_box.l > nbox.l)
                    {
                        backup_result = neighbour;
                    }
                }
            }
        }
        if result != NIL { result } else { backup_result }
    }
}
