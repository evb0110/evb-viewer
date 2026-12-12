//! Bounded spatial glyph intersector matching PDF.js `Intersector` semantics
//! (`src/core/intersector.js`) for opt-in link annotation `overlaidText`.

use super::Decline;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
pub(crate) struct LinkCaption {
    pub(crate) text: String,
    pub(crate) clipped: bool,
}

// Test adjacent characters without joining the entire page or treating
// independently breakable ideographs as one long word.
fn continues_word(left: Option<char>, right: Option<char>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    if !(left.is_alphanumeric() && right.is_alphanumeric()) {
        return false;
    }
    if left.is_ascii() && right.is_ascii() {
        return true;
    }
    let mut pair = [0; 8];
    let split = left.encode_utf8(&mut pair).len();
    let len = split + right.encode_utf8(&mut pair[split..]).len();
    std::str::from_utf8(&pair[..len]).is_ok_and(|s| s.split_word_bounds().nth(1).is_none())
}

const STEPS: usize = 64;
pub(crate) const MAX_LINK_TARGETS: usize = 512;
const MAX_GRID_ENTRIES: usize = 131_072;
const MAX_SINGLE_CAPTION_BYTES: usize = 8 * 1024;
const MAX_TOTAL_CAPTION_BYTES: usize = 256 * 1024;
const MAX_EXTRA_CHARS_BYTES: usize = 64;
const MAX_INTERSECTOR_WORK_STEPS: usize = 500_000;

/// One link annotation's page-space intersection target (normalized `[min_x,
/// min_y, max_x, max_y]` bounding box and optional per-quad boxes).
#[derive(Clone, Debug)]
pub(crate) struct LinkTextTarget {
    pub(crate) rect: [f64; 4],
    pub(crate) quads: Vec<[f64; 4]>,
}

struct SingleIntersector {
    target_index: usize,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    quads: Vec<[f64; 4]>,
    last_quad: Option<usize>,
    text: String,
    clipped: bool,
    last_hit: usize,
    overflowed: bool,
}

impl SingleIntersector {
    fn from_target(target_index: usize, target: &LinkTextTarget) -> Option<Self> {
        let (min_x, min_y, max_x, max_y, quads) = if target.quads.is_empty() {
            let [x0, y0, x1, y1] = target.rect;
            (x0, y0, x1, y1, Vec::new())
        } else {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for &[qx0, qy0, qx1, qy1] in &target.quads {
                if !(qx0.is_finite() && qy0.is_finite() && qx1.is_finite() && qy1.is_finite()) {
                    return None;
                }
                min_x = min_x.min(qx0);
                min_y = min_y.min(qy0);
                max_x = max_x.max(qx1);
                max_y = max_y.max(qy1);
            }
            let stored = if target.quads.len() > 1 {
                target.quads.clone()
            } else {
                Vec::new()
            };
            (min_x, min_y, max_x, max_y, stored)
        };

        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite())
            || min_x >= max_x
            || min_y >= max_y
        {
            return None;
        }

        Some(Self {
            target_index,
            min_x,
            min_y,
            max_x,
            max_y,
            quads,
            last_quad: None,
            text: String::new(),
            clipped: false,
            last_hit: 0,
            overflowed: false,
        })
    }

    fn intersects(&mut self, x: f64, y: f64) -> bool {
        if self.min_x >= x || self.max_x <= x || self.min_y >= y || self.max_y <= y {
            return false;
        }
        if self.quads.is_empty() {
            return true;
        }
        if let Some(idx) = self.last_quad {
            let q = self.quads[idx];
            if q[0] < x && x < q[2] && q[1] < y && y < q[3] {
                return true;
            }
            self.last_quad = None;
        }
        for (idx, q) in self.quads.iter().enumerate() {
            if q[0] < x && x < q[2] && q[1] < y && y < q[3] {
                self.last_quad = Some(idx);
                return true;
            }
        }
        false
    }

    fn append(
        &mut self,
        separator: &str,
        glyph: &str,
        remaining: &mut usize,
    ) -> Result<(), Decline> {
        let added = separator.len().saturating_add(glyph.len());
        if self.text.len().saturating_add(added) > MAX_SINGLE_CAPTION_BYTES {
            self.overflowed = true;
            self.text.clear();
            return Ok(());
        }
        *remaining = remaining
            .checked_sub(added)
            .ok_or(Decline::BudgetExceeded)?;
        self.text.push_str(separator);
        self.text.push_str(glyph);
        Ok(())
    }
}

pub(super) struct LinkTextIntersector {
    target_count: usize,
    intersectors: Vec<SingleIntersector>,
    grid: Vec<Vec<u16>>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    inv_x_ratio: f64,
    inv_y_ratio: f64,
    remaining_caption_bytes: usize,
    remaining_work_steps: usize,
    // Compare only consecutive hits, including transitions out of the grid.
    last_char: Option<char>,
    glyph_count: usize,
    separator: String,
    previous_hits: Vec<u16>,
    hits: Vec<u16>,
}

impl LinkTextIntersector {
    pub(super) fn new(targets: &[LinkTextTarget]) -> Result<Self, Decline> {
        if targets.len() > MAX_LINK_TARGETS {
            return Err(Decline::BudgetExceeded);
        }
        let mut intersectors = Vec::with_capacity(targets.len());
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for (idx, target) in targets.iter().enumerate() {
            let Some(single) = SingleIntersector::from_target(idx, target) else {
                continue;
            };
            min_x = min_x.min(single.min_x);
            min_y = min_y.min(single.min_y);
            max_x = max_x.max(single.max_x);
            max_y = max_y.max(single.max_y);
            intersectors.push(single);
        }

        if intersectors.is_empty() {
            return Ok(Self {
                target_count: targets.len(),
                intersectors,
                grid: Vec::new(),
                min_x: 0.0,
                min_y: 0.0,
                max_x: 0.0,
                max_y: 0.0,
                inv_x_ratio: 0.0,
                inv_y_ratio: 0.0,
                remaining_caption_bytes: MAX_TOTAL_CAPTION_BYTES,
                remaining_work_steps: MAX_INTERSECTOR_WORK_STEPS,
                last_char: None,
                glyph_count: 0,
                separator: String::new(),
                previous_hits: Vec::new(),
                hits: Vec::new(),
            });
        }

        let span_x = max_x - min_x;
        let span_y = max_y - min_y;
        let inv_x_ratio = if span_x > 0.0 && span_x.is_finite() {
            (STEPS - 1) as f64 / span_x
        } else {
            0.0
        };
        let inv_y_ratio = if span_y > 0.0 && span_y.is_finite() {
            (STEPS - 1) as f64 / span_y
        } else {
            0.0
        };

        let mut grid = vec![Vec::new(); STEPS * STEPS];
        let mut total_entries = 0usize;
        for (slot, single) in intersectors.iter().enumerate() {
            let (gx0, gy0) = grid_coords(
                single.min_x,
                single.min_y,
                min_x,
                min_y,
                inv_x_ratio,
                inv_y_ratio,
            );
            let (gx1, gy1) = grid_coords(
                single.max_x,
                single.max_y,
                min_x,
                min_y,
                inv_x_ratio,
                inv_y_ratio,
            );
            let slot_u16 = slot as u16;
            for gy in gy0..=gy1 {
                let row = gy * STEPS;
                for gx in gx0..=gx1 {
                    total_entries = total_entries.saturating_add(1);
                    if total_entries > MAX_GRID_ENTRIES {
                        return Err(Decline::BudgetExceeded);
                    }
                    grid[row + gx].push(slot_u16);
                }
            }
        }

        Ok(Self {
            target_count: targets.len(),
            intersectors,
            grid,
            min_x,
            min_y,
            max_x,
            max_y,
            inv_x_ratio,
            inv_y_ratio,
            remaining_caption_bytes: MAX_TOTAL_CAPTION_BYTES,
            remaining_work_steps: MAX_INTERSECTOR_WORK_STEPS,
            last_char: None,
            glyph_count: 0,
            separator: String::new(),
            previous_hits: Vec::new(),
            hits: Vec::new(),
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.intersectors.is_empty()
    }

    pub(super) fn add_glyph(&mut self, x: f64, y: f64, glyph: &str) -> Result<(), Decline> {
        let joined = continues_word(self.last_char, glyph.chars().next());
        self.last_char = glyph.chars().next_back();
        self.glyph_count += 1;
        let cell = if self.min_x <= x && x <= self.max_x && self.min_y <= y && y <= self.max_y {
            let (gx, gy) = grid_coords(
                x,
                y,
                self.min_x,
                self.min_y,
                self.inv_x_ratio,
                self.inv_y_ratio,
            );
            &self.grid[gy * STEPS + gx][..]
        } else {
            &[]
        };
        self.remaining_work_steps = self
            .remaining_work_steps
            .checked_sub(cell.len())
            .ok_or(Decline::BudgetExceeded)?;
        for &slot in cell {
            let single = &mut self.intersectors[usize::from(slot)];
            if single.overflowed || !single.intersects(x, y) {
                continue;
            }
            let consecutive = single.last_hit == self.glyph_count - 1 && !single.text.is_empty();
            single.clipped |= joined && !consecutive;
            let separator = if consecutive {
                self.separator.as_str()
            } else {
                ""
            };
            single.append(separator, glyph, &mut self.remaining_caption_bytes)?;
            single.last_hit = self.glyph_count;
            self.hits.push(slot);
        }
        if joined {
            for &slot in &self.previous_hits {
                let single = &mut self.intersectors[usize::from(slot)];
                single.clipped |= single.last_hit != self.glyph_count;
            }
        }
        self.separator.clear();
        std::mem::swap(&mut self.previous_hits, &mut self.hits);
        self.hits.clear();
        Ok(())
    }

    pub(super) fn add_extra_char(&mut self, ch: &str) {
        self.last_char = None;
        if !self.previous_hits.is_empty()
            && self.separator.len() + ch.len() <= MAX_EXTRA_CHARS_BYTES
        {
            self.separator.push_str(ch);
        }
    }

    pub(super) fn finish(self) -> Vec<Option<LinkCaption>> {
        let mut out = vec![None; self.target_count];
        for single in self.intersectors {
            if !single.overflowed && !single.text.trim().is_empty() {
                out[single.target_index] = Some(LinkCaption {
                    text: single.text,
                    clipped: single.clipped,
                });
            }
        }
        out
    }
}

#[inline]
fn grid_coords(
    x: f64,
    y: f64,
    min_x: f64,
    min_y: f64,
    inv_x_ratio: f64,
    inv_y_ratio: f64,
) -> (usize, usize) {
    let max_idx = (STEPS - 1) as isize;
    let gx = (((x - min_x) * inv_x_ratio).floor() as isize).clamp(0, max_idx) as usize;
    let gy = (((y - min_y) * inv_y_ratio).floor() as isize).clamp(0, max_idx) as usize;
    (gx, gy)
}
