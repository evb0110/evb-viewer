//! The outer acquisition zone: what lies between a raster edge of the sheet
//! and the leaf's own boundary on that side.
//!
//! Beyond a leaf's edges a scan shows what the book rested on and what held
//! it: a comb binding's rings, the stacked edges of the other leaves, the
//! leaf's own edge as a thin broken line, a scanner bar or rail. They differ
//! in shape, but all of them stand in narrow bands parallel to the raster
//! edge, and the page's print starts only after a stretch of clean paper. The
//! zone is everything from the raster edge through the innermost such band
//! that clean paper separates from the print.
//!
//! Print never qualifies a band: text of any script is not a vertical sliver,
//! not a speck and no taller than a line of type, so a band mostly made of
//! such shapes ends the search. The zone abstains when a text-shaped mark
//! stands inside it outside every band, such as a marginal note cut by a tight
//! scan, or when ink inside it reaches past it on the page's own rows, as a
//! table or frame rule joins its cross rules. A leaf's corner joins the next
//! side's edge only at the sheet's ends.

use super::{row_groups, Scale, TrackSearch};
use scan_primitives::ComponentMap;

/// Deepest the leaf's boundary may lie from the raster edge.
pub(super) const ZONE_WINDOW_MM: f64 = 25.0;
/// Clean paper the zone needs between itself and the page's print.
pub(super) const ZONE_CORRIDOR_MM: f64 = 4.0;
/// Share of the edge a band must ink somewhere across its depth.
const BAND_MIN_COVERAGE: f64 = 0.04;
/// Most of the edge a corridor depth may ink; stray specks stay below it.
const CORRIDOR_MAX_COVERAGE: f64 = 0.02;
/// Depths this close belong to one band.
const BAND_GAP_MM: f64 = 1.0;
/// Widest band: fanned leaf edges reach about ten millimetres.
const BAND_MAX_MM: f64 = 12.0;
/// Most of a band's ink that text-shaped components may carry.
const BAND_MAX_TEXT_SHARE: f64 = 0.25;
/// Share of each end of the edge left out of coverage, where the next side's
/// bars and the leaf's corners run across.
const COVERAGE_MARGIN_FRACTION: f64 = 0.06;
const TEXT_MIN_HEIGHT_MM: f64 = 0.8;
const TEXT_MAX_HEIGHT_MM: f64 = 6.0;
const TEXT_MIN_WIDTH_MM: f64 = 0.6;
const SLIVER_ASPECT: usize = 4;
/// Marks set side by side that make a line of type.
const LINE_MIN_MARKS: usize = 3;
/// Share of a mark's height its neighbour's baseline or top line may differ
/// by within a line of type.
const LINE_ALIGNMENT: f64 = 0.15;

#[derive(Clone, Copy, Debug)]
pub(super) enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

/// One side of the sheet seen from its raster edge: `depth` runs inward from
/// the edge and `along` runs down it.
#[derive(Clone, Copy)]
struct Frame {
    side: Side,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
}

impl Frame {
    fn across(&self) -> usize {
        match self.side {
            Side::Left | Side::Right => self.right + 1 - self.left,
            Side::Top | Side::Bottom => self.bottom + 1 - self.top,
        }
    }

    fn along(&self) -> (usize, usize) {
        match self.side {
            Side::Left | Side::Right => (self.top, self.bottom),
            Side::Top | Side::Bottom => (self.left, self.right),
        }
    }

    /// The pixel `(x, y)` at `depth` from the edge and `along` it.
    fn point(&self, depth: usize, along: usize) -> (usize, usize) {
        match self.side {
            Side::Left => (self.left + depth, along),
            Side::Right => (self.right - depth, along),
            Side::Top => (along, self.top + depth),
            Side::Bottom => (along, self.bottom - depth),
        }
    }

    /// A component's nearest and farthest depth from the edge.
    fn depths(&self, component: &scan_primitives::Component) -> (usize, usize) {
        let last = self.across() - 1;
        let (near, far) = match self.side {
            Side::Left => (
                component.left.saturating_sub(self.left),
                component.right.saturating_sub(self.left),
            ),
            Side::Right => (
                self.right.saturating_sub(component.right),
                self.right.saturating_sub(component.left),
            ),
            Side::Top => (
                component.top.saturating_sub(self.top),
                component.bottom.saturating_sub(self.top),
            ),
            Side::Bottom => (
                self.bottom.saturating_sub(component.bottom),
                self.bottom.saturating_sub(component.top),
            ),
        };
        (near.min(last), far.min(last))
    }

    fn spans(&self, component: &scan_primitives::Component) -> (usize, usize) {
        match self.side {
            Side::Left | Side::Right => (component.top, component.bottom),
            Side::Top | Side::Bottom => (component.left, component.right),
        }
    }

    /// The zone through `end` as `(left, right, top, bottom)`, ends exclusive.
    fn rect(&self, end: usize) -> (usize, usize, usize, usize) {
        let (x, y) = self.point(end, 0);
        match self.side {
            Side::Left => (self.left, x + 1, self.top, self.bottom + 1),
            Side::Right => (x, self.right + 1, self.top, self.bottom + 1),
            Side::Top => (self.left, self.right + 1, self.top, y + 1),
            Side::Bottom => (self.left, self.right + 1, y, self.bottom + 1),
        }
    }
}

/// The zone on `side` as `(left, right, top, bottom)` with exclusive ends, or
/// `None` when the side has no outer boundary or the zone would take print.
/// Along-edge positions inside `owned` belong to other acquisition marks, such
/// as a side zone or a binding track crossing the head or tail: they neither
/// ink a band nor join print.
pub(super) fn outer_zone(
    search: &TrackSearch<'_>,
    scale: &Scale,
    components: &ComponentMap,
    sheet: (usize, usize, usize, usize),
    side: Side,
    owned: &[(usize, usize)],
) -> Option<(usize, usize, usize, usize)> {
    let ink = &search.ink.ink;
    let (left, right, top, bottom) = sheet;
    let frame = Frame {
        side,
        left,
        right,
        top,
        bottom,
    };
    let across = frame.across();
    let (first, last) = frame.along();
    let length = last + 1 - first;
    let px = |millimetres: f64| scale.px(millimetres);
    let window = px(ZONE_WINDOW_MM).min(across / 4);
    let gap = px(BAND_GAP_MM);
    let corridor = px(ZONE_CORRIDOR_MM);
    let span = (window + gap + corridor + 2).min(across);
    let margin = (length as f64 * COVERAGE_MARGIN_FRACTION) as usize;
    let own = |along: usize| {
        owned
            .iter()
            .any(|&(low, high)| low <= along && along < high)
    };
    let sampled: Vec<usize> = (first + margin..=last.saturating_sub(margin))
        .filter(|&along| !own(along))
        .collect();
    if sampled.len() < length / 2 || span <= corridor {
        return None;
    }
    let coverage: Vec<f64> = (0..span)
        .map(|depth| {
            sampled
                .iter()
                .filter(|&&along| {
                    let (x, y) = frame.point(depth, along);
                    ink.get(x, y)
                })
                .count() as f64
                / sampled.len() as f64
        })
        .collect();
    let labels_through = |depths: std::ops::RangeInclusive<usize>, along: &[usize]| {
        let mut labels: Vec<u32> = depths
            .flat_map(|depth| along.iter().map(move |&along| frame.point(depth, along)))
            .map(|(x, y)| components.label_at(x, y))
            .filter(|&label| label != 0)
            .collect();
        labels.sort_unstable();
        labels.dedup();
        labels
    };
    // Any inked run of depths is a band; one that somewhere inks enough of
    // the edge is a structure's core, and a faint band beside it, such as a
    // second leaf edge, belongs with it.
    let mut bands: Vec<(usize, usize)> = Vec::new();
    for depth in (0..span).filter(|&depth| coverage[depth] > CORRIDOR_MAX_COVERAGE) {
        match bands.last_mut() {
            Some(band) if depth - band.1 <= gap => band.1 = depth,
            _ => bands.push((depth, depth)),
        }
    }
    // Text sets its marks side by side on a shared baseline or, in Hebrew, a
    // shared top line; the fragments of broken or stacked leaf edges stand
    // alone in their rows or at random offsets. So a thin mark of text height
    // is text only beside another one aligned with it.
    let text_height = |component: &scan_primitives::Component| {
        let height = (component.bottom + 1 - component.top) as f64;
        height >= scale.mm(TEXT_MIN_HEIGHT_MM) && height <= scale.mm(TEXT_MAX_HEIGHT_MM)
    };
    let everywhere: Vec<usize> = (first..=last).collect();
    let nearby: Vec<&scan_primitives::Component> = labels_through(0..=span - 1, &everywhere)
        .into_iter()
        .map(|label| &components.components()[label as usize - 1])
        .filter(|component| text_height(component))
        .collect();
    let x_height = search
        .x_height_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| scale.mm(super::DEFAULT_X_HEIGHT_MM));
    let reach = x_height.ceil() as usize;
    let mut text = vec![false; components.components().len() + 1];
    for component in &nearby {
        let height = component.bottom + 1 - component.top;
        let width = component.right + 1 - component.left;
        text[component.label as usize] = width as f64 > scale.mm(TEXT_MIN_WIDTH_MM)
            && height <= SLIVER_ASPECT * width
            || nearby.iter().any(|other| {
                let tolerance = ((height.min(other.bottom + 1 - other.top) as f64 * LINE_ALIGNMENT)
                    .round() as usize)
                    .max(1);
                other.label != component.label
                    && (component.top.abs_diff(other.top) <= tolerance
                        || component.bottom.abs_diff(other.bottom) <= tolerance)
                    && other.left <= component.right + reach
                    && component.left <= other.right + reach
            });
    }
    let text_shaped = |component: &scan_primitives::Component| text[component.label as usize];
    // A line of type: three or more text-shaped marks, none of them a sliver,
    // set side by side. Rules and edges never read that way, so a running
    // head or a note's line is print whatever ink shares its band.
    let wide = |component: &scan_primitives::Component| {
        let height = component.bottom + 1 - component.top;
        let width = component.right + 1 - component.left;
        text_shaped(component)
            && width as f64 > scale.mm(TEXT_MIN_WIDTH_MM)
            && height <= SLIVER_ASPECT * width
    };
    let holds_a_line = |labels: &[u32]| {
        let mut marks: Vec<&scan_primitives::Component> = labels
            .iter()
            .map(|&label| &components.components()[label as usize - 1])
            .filter(|component| wide(component))
            .collect();
        marks.sort_by_key(|component| component.left);
        marks.iter().enumerate().any(|(index, mark)| {
            let mut chain = vec![*mark];
            for other in &marks[index + 1..] {
                let last = chain[chain.len() - 1];
                let overlap =
                    last.bottom.min(other.bottom) as isize - last.top.max(other.top) as isize + 1;
                let height = (last.bottom + 1 - last.top).min(other.bottom + 1 - other.top);
                if other.left > last.right + reach {
                    break;
                }
                if 2 * overlap >= height as isize {
                    chain.push(*other);
                }
            }
            chain.len() >= LINE_MIN_MARKS
        })
    };
    let contact = px(super::CONTACT_MM);
    let mut end = None;
    let mut cored = false;
    let mut structures = Vec::new();
    for &(start, band_end) in &bands {
        if start > window {
            break;
        }
        let labels = labels_through(start..=band_end, &sampled);
        if holds_a_line(&labels) {
            break;
        }
        let (mut area, mut text_area) = (0usize, 0usize);
        for &label in &labels {
            let component = &components.components()[label as usize - 1];
            area += component.area;
            if text_shaped(component) {
                text_area += component.area;
            }
        }
        if area > 0 && text_area as f64 > BAND_MAX_TEXT_SHARE * area as f64 {
            break;
        }
        if band_end + 1 - start > px(BAND_MAX_MM) {
            break;
        }
        // A wide side plate can have the same silhouette as a scanner bed.
        // Look for sustained tone changes along the edge, not just the gradient
        // across a binding shadow. Measure the band without its paper halo.
        let depth = band_end + 1 - start;
        if matches!(side, Side::Left | Side::Right) && depth > px(super::MAX_TRUNK_RUN_MM) {
            let mut band = scan_primitives::GrayImage::new(depth, sampled.len(), 0);
            let mut levels = Vec::with_capacity(sampled.len());
            for (row, &along) in sampled.iter().enumerate() {
                let values = band.row_mut(row);
                for (i, value) in values.iter_mut().enumerate() {
                    let (x, y) = frame.point(start + i, along);
                    *value = search.raw.get(x, y);
                }
                levels.push(values.iter().map(|&v| usize::from(v)).sum::<usize>() / depth);
            }
            let tail = levels.len() / 10;
            let high = levels.len() - 1 - tail;
            // A broken sheet edge mixed with light paper also produces
            // midtones after resampling. A dark plate stays dark across
            // its width even at the brighter end of the row averages.
            let bright = *levels.select_nth_unstable(high).1;
            let spread = bright - *levels.select_nth_unstable(tail).1;
            if bright < 128
                && spread as f64 > 2. * super::GROW_CONTRAST
                && crate::tonal_evidence::measure_bilevel_tonal_evidence(&band)
                    .requires_tonal_preservation()
            {
                break;
            }
        }
        // At head and tail, print runs in lines along the edge too: running
        // heads, folios, head and foot rules. A leaf's edge or a scanner bar
        // is the edge of something larger than the page, so it runs past the
        // print to both ends of the edge, or into the marks owned there.
        if matches!(side, Side::Top | Side::Bottom) {
            let inked: Vec<usize> = (first..=last)
                .filter(|&along| {
                    (start..=band_end).any(|depth| {
                        let (x, y) = frame.point(depth, along);
                        ink.get(x, y)
                    })
                })
                .collect();
            let reaches = |from: usize, to: usize| to <= from + contact || (from..to).all(&own);
            let runs_through = match (inked.first(), inked.last()) {
                (Some(&low), Some(&high)) => reaches(first, low) && reaches(high + 1, last + 1),
                _ => false,
            };
            if !runs_through {
                break;
            }
        }
        cored |= coverage[start..=band_end]
            .iter()
            .any(|&share| share >= BAND_MIN_COVERAGE);
        structures.push((start.saturating_sub(gap), band_end + gap));
        let clear_to = band_end + corridor;
        if cored
            && clear_to < span
            && coverage[band_end + 1..=clear_to]
                .iter()
                .all(|&share| share <= CORRIDOR_MAX_COVERAGE)
        {
            end = Some(band_end);
        }
    }
    // A solid rail has its own measured edge. A short branch and the
    // clustering gap are not part of it. Broken leaf fans still need
    // the gap between their individual streaks.
    let end = end?;
    // Only a flush gray rail has a definite sheet edge. An inset rail
    // still needs the gap to cover the shading beside its track.
    let solid = coverage[0] >= 1.0
        || (0..=end).any(|depth| {
            sampled.iter().all(|&along| {
                let (x, y) = frame.point(depth, along);
                search.raw.get(x, y) <= super::HARD_INK_SEED
            })
        });
    let end = if solid {
        coverage[..=end]
            .iter()
            .rposition(|&share| share >= BAND_MIN_COVERAGE)?
    } else {
        (end + gap).min(span - 1)
    };
    let strip = (end + 1)..=(end + corridor).min(across - 1);
    let strip_width = strip.clone().count();
    let inside = labels_through(0..=end, &everywhere);
    if holds_a_line(&inside) {
        return None;
    }
    for label in inside {
        let component = &components.components()[label as usize - 1];
        let (near, far) = frame.depths(component);
        if far > end {
            // A rule crossing the clean paper past the zone joins print: a
            // frame meets its cross rules there, a table its rows. A scanner
            // bar, a leaf's corner or another acquisition mark crosses it only
            // at the sheet's ends or inside that mark's own owner.
            let (low, high) = frame.spans(component);
            let crossing: Vec<usize> = (low..=high)
                .filter(|&along| {
                    let inked = strip
                        .clone()
                        .filter(|&depth| {
                            let (x, y) = frame.point(depth, along);
                            components.label_at(x, y) == label
                        })
                        .count();
                    4 * inked >= 3 * strip_width
                })
                .collect();
            let joins_print = row_groups(&crossing, 1).into_iter().any(|(low, high)| {
                low > first + contact && high + contact < last && !(low..=high).all(&own)
            });
            if joins_print {
                return None;
            }
        } else if text_shaped(component)
            && !structures
                .iter()
                .any(|&(low, high)| low <= near && far <= high)
        {
            // A text-shaped mark outside every structure is print, such as a
            // marginal note cut by a tight scan.
            return None;
        }
    }
    let (x0, x1, y0, y1) = frame.rect(end);
    if search
        .manual_protected
        .is_some_and(|manual| (y0..y1).any(|y| (x0..x1).any(|x| manual.get(x, y))))
    {
        return None;
    }
    Some((x0, x1, y0, y1))
}
