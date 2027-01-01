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
const ZONE_WINDOW_MM: f64 = 25.0;
/// Clean paper the zone needs between itself and the page's print.
const ZONE_CORRIDOR_MM: f64 = 4.0;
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
    // shared top line, fuses adjacent letters into multi-stroke words, or
    // stacks uniform glyphs in a vertical column. Broken or stacked leaf-edge
    // fragments stand alone as simple blobs at random rows, so inside a band a
    // mark counts as text only with an aligned neighbour or multi-stroke word
    // structure.
    let text_height = |component: &scan_primitives::Component| {
        let height = (component.bottom + 1 - component.top) as f64;
        height >= scale.mm(TEXT_MIN_HEIGHT_MM) && height <= scale.mm(TEXT_MAX_HEIGHT_MM)
    };
    let wide = |component: &scan_primitives::Component| {
        let height = component.bottom + 1 - component.top;
        let width = component.right + 1 - component.left;
        text_height(component)
            && width as f64 > scale.mm(TEXT_MIN_WIDTH_MM)
            && height <= SLIVER_ASPECT * width
    };
    let stroke_rows = |component: &scan_primitives::Component, min_runs: usize| {
        (component.top..=component.bottom)
            .filter(|&y| {
                let mut runs = 0usize;
                let mut in_run = false;
                for x in component.left..=component.right {
                    let hit = components.label_at(x, y) == component.label;
                    if hit && !in_run {
                        runs += 1;
                        if runs == min_runs {
                            return true;
                        }
                    }
                    in_run = hit;
                }
                false
            })
            .count()
    };
    let fused_word = |component: &scan_primitives::Component| {
        let height = component.bottom + 1 - component.top;
        wide(component) && 3 * stroke_rows(component, 3) >= height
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
        let aligned = nearby.iter().any(|other| {
            let other_h = other.bottom + 1 - other.top;
            let min_h = height.min(other_h);
            let max_h = height.max(other_h);
            let tolerance = ((min_h as f64 * LINE_ALIGNMENT).round() as usize).max(1);
            other.label != component.label
                && max_h <= 2 * min_h
                && (component.top.abs_diff(other.top) <= tolerance
                    || component.bottom.abs_diff(other.bottom) <= tolerance)
                && other.left <= component.right + reach
                && component.left <= other.right + reach
        });
        text[component.label as usize] = aligned || fused_word(component);
    }
    let text_shaped = |component: &scan_primitives::Component| text[component.label as usize];
    // A line of type: three or more wide marks set side by side, or stacked
    // vertically at uniform glyph height with internal stroke structure (for
    // vertical CJK, vertical titles, and margin line numbers). Rules, solid
    // comb punches, and broken leaf edges never read that way.
    let holds_a_line = |labels: &[u32]| {
        let mut marks: Vec<&scan_primitives::Component> = labels
            .iter()
            .map(|&label| &components.components()[label as usize - 1])
            .filter(|component| wide(component))
            .collect();
        if marks.len() < LINE_MIN_MARKS {
            return false;
        }
        marks.sort_by_key(|component| component.left);
        if marks.iter().enumerate().any(|(index, mark)| {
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
        }) {
            return true;
        }
        marks.retain(|component| {
            let height = component.bottom + 1 - component.top;
            4 * height >= 3 * reach && 4 * stroke_rows(component, 2) >= height
        });
        marks.sort_by_key(|component| component.top);
        marks.iter().enumerate().any(|(index, mark)| {
            let mut chain = vec![*mark];
            for other in &marks[index + 1..] {
                let last = chain[chain.len() - 1];
                let last_h = last.bottom + 1 - last.top;
                let other_h = other.bottom + 1 - other.top;
                let min_h = last_h.min(other_h);
                if other.top > last.bottom + min_h.max(reach) {
                    break;
                }
                let overlap =
                    last.right.min(other.right) as isize - last.left.max(other.left) as isize + 1;
                let width = (last.right + 1 - last.left).min(other.right + 1 - other.left);
                let tolerance = ((min_h as f64 * LINE_ALIGNMENT).round() as usize).max(1);
                if 2 * overlap >= width as isize && last_h.abs_diff(other_h) <= tolerance {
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
        structures.push((start, band_end));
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
        } else if (wide(component) || text_shaped(component))
            && !structures.iter().any(|&(start, band_end)| {
                far <= band_end + gap && (start <= far || start.saturating_sub(gap) <= near)
            })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edge_artifacts::vertical_tracks::local_ink;
    use scan_primitives::GrayImage;

    const WIDTH: usize = 800;
    const HEIGHT: usize = 1200;
    const DPI: f64 = 150.0;

    fn blank_page_with_body_text() -> GrayImage {
        let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
        for row in 0..32 {
            let y = 120 + row * 28;
            for glyph in 0..40 {
                fill(&mut image, 120 + glyph * 12, y, 7, 12, 0);
            }
        }
        image
    }

    fn fill(image: &mut GrayImage, x0: usize, y0: usize, w: usize, h: usize, value: u8) {
        for y in y0..(y0 + h).min(image.height()) {
            for x in x0..(x0 + w).min(image.width()) {
                image.set(x, y, value);
            }
        }
    }

    fn run_outer_zone(image: &GrayImage, side: Side) -> Option<(usize, usize, usize, usize)> {
        let ink = local_ink(image, DPI);
        let components = ComponentMap::from_binary(&ink.ink);
        let search = TrackSearch {
            raw: image,
            color: None,
            ink: &ink,
            dpi: DPI,
            binding_hints: &[],
            allow_divider: false,
            seam_supported: false,
            outer_sides: [true, true],
            manual_protected: None,
            x_height_px: Some(12.0),
        };
        let scale = Scale {
            px_per_mm: DPI / 25.4,
        };
        outer_zone(
            &search,
            &scale,
            &components,
            (0, WIDTH - 1, 0, HEIGHT - 1),
            side,
            &[],
        )
    }

    #[test]
    fn broken_wide_edge_dirt_and_overlapping_tear_are_owned() {
        let mut image = blank_page_with_body_text();
        // Scattered wide dark edge chunks along the right sheet edge, plus a
        // wider torn flap that reaches outward toward the raster edge.
        for &(y, w, h, inset) in &[
            (180usize, 10usize, 16usize, 10usize),
            (310, 12, 18, 12),
            (460, 9, 15, 11),
            (620, 14, 22, 10),
            (790, 11, 17, 13),
            (940, 10, 19, 11),
        ] {
            fill(&mut image, WIDTH - inset - w, y, w, h, 0);
        }
        // Edge tear extending from depth 2 to depth 20 (overlapping band 10..24).
        fill(&mut image, WIDTH - 20, 1050, 18, 22, 0);

        let zone = run_outer_zone(&image, Side::Right);
        let (x0, x1, y0, y1) = zone.expect("broken edge dirt band should be owned");
        assert_eq!((x1, y0, y1), (WIDTH, 0, HEIGHT));
        assert!(x0 <= WIDTH - 24, "zone must cover the dirt band: x0={x0}");
        assert!(x0 > 620, "zone must stay clear of body text: x0={x0}");
    }

    #[test]
    fn fused_multi_stroke_word_near_edge_stays_authored() {
        let mut image = blank_page_with_body_text();
        // Single connected component shaped like a fused word (4 vertical
        // strokes joined by a baseline bar, >3 horizontal runs on most rows).
        for &(y, x) in &[(260usize, 24usize), (420, 24), (580, 24), (740, 24)] {
            for stem in 0..4 {
                fill(&mut image, x + stem * 7, y, 3, 14, 0);
            }
            fill(&mut image, x, y + 11, 24, 3, 0);
        }

        assert_eq!(run_outer_zone(&image, Side::Left), None);
    }

    #[test]
    fn vertical_text_column_near_edge_stays_authored() {
        let mut image = blank_page_with_body_text();
        // Vertical stack of structured glyphs (hollow frames with >=2
        // horizontal runs per row) standing in the outer corridor.
        for row in 0..6 {
            let y = 200 + row * 24;
            fill(&mut image, 20, y, 14, 2, 0);
            fill(&mut image, 20, y + 12, 14, 2, 0);
            fill(&mut image, 20, y, 2, 14, 0);
            fill(&mut image, 32, y, 2, 14, 0);
        }

        assert_eq!(run_outer_zone(&image, Side::Left), None);
    }

    #[test]
    fn solid_vertical_edge_punches_without_internal_strokes_are_owned() {
        let mut image = blank_page_with_body_text();
        // Solid uniform comb-like punches along the edge have only 1 run per
        // row and must not be mistaken for a vertical column of glyphs.
        for row in 0..10 {
            let y = 180 + row * 32;
            fill(&mut image, 12, y, 10, 14, 0);
        }

        let zone = run_outer_zone(&image, Side::Left);
        let (x0, x1, _, _) = zone.expect("solid edge punches should be owned");
        assert_eq!(x0, 0);
        assert!(
            (22..100).contains(&x1),
            "unexpected zone right edge x1={x1}"
        );
    }

    #[test]
    fn corner_folio_extending_inward_past_edge_rail_keeps_outer_zone_off() {
        let mut image = blank_page_with_body_text();
        // Flush thin rail along the left raster edge (depths 0..4) plus an
        // inset broken leaf edge at depth 32 so the candidate zone covers 0..38.
        fill(&mut image, 0, 80, 4, HEIGHT - 160, 0);
        for y in (100..HEIGHT - 100).step_by(24) {
            fill(&mut image, 32, y, 2, 12, 0);
        }
        // Lone text-sized mark inside the top 6% margin extending inward past
        // the rail + clustering gap (depth 2..20, gap is 6 px at 150 DPI).
        fill(&mut image, 2, 24, 18, 14, 0);

        assert_eq!(run_outer_zone(&image, Side::Left), None);
    }
}
