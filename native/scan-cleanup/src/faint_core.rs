//! Printed weight of faint marks kept in Auto black and white.
//!
//! A preserved faint mark is admitted as a whole component, so its footprint
//! includes every pixel that is merely paper-tinted. Printing that footprint
//! as ink inflates a pencil line into a solid blob. Each mark prints the
//! pixels at least a third as deep below paper as its own deepest pixel, plus
//! the darkest footprint path that joins any core pieces the threshold split
//! apart, so every footprint component still prints as one component.

use crate::mode_select::{
    chroma::is_leaf_edge_strip, grayscale_percentile, LuminanceEvidence, BLANK_EDGE_DIFFERENCE,
};
use scan_primitives::{BinaryImage, Component, ComponentMap, GrayImage};

/// Partition shallow components by stroke-width, curvature, and core continuity,
/// on one census. Halo-merged reverse-side show-through word blobs shatter into
/// three or more disconnected dark glyph cores at 70% of their 90th-percentile
/// depth with no single dominant stroke, whereas continuous faint pencil strokes
/// and rings stay cohesive (one stroke or a two-piece stroke with a light middle).
pub(crate) fn faint_stroke_masks(
    image: &GrayImage,
    luminance: LuminanceEvidence,
) -> [Option<BinaryImage>; 2] {
    let paper = grayscale_percentile(image, 0.7);
    let maximum_depth = luminance.mode_distance * 0.5;
    // Ghost reverse-side show-through sits barely above the 12-level floor
    // (15-21 levels below paper), whereas genuine faint pencil notes and rings
    // reach at least ~24 levels below paper at their core. Require each
    // preserved faint mark to clear this peak-depth floor so ghost show-through
    // stays rejected without dropping faint pencil annotations.
    const MINIMUM_FAINT_MARK_PEAK_DEPTH: u8 = 24;
    let minimum_peak_depth = MINIMUM_FAINT_MARK_PEAK_DEPTH;
    let marks = if paper >= BLANK_EDGE_DIFFERENCE {
        let cutoff = paper - BLANK_EDGE_DIFFERENCE;
        if cutoff == u8::MAX {
            BinaryImage::from_row_words(image.width(), image.height(), |_y, out| {
                out.fill(u32::MAX);
            })
        } else {
            scan_primitives::threshold::threshold_global(image, cutoff + 1)
        }
    } else {
        BinaryImage::new(image.width(), image.height())
    };
    let map = ComponentMap::from_binary(&marks);
    let runs = map.runs_by_component();
    let component_depth_bounds = |component: &Component| {
        let mut max_depth = 0u8;
        for &(ry, rx0, rx1) in runs.runs_for(component.label) {
            let row = image.row(ry as usize);
            for &px in &row[rx0 as usize..rx1 as usize] {
                let depth = paper.saturating_sub(px);
                max_depth = max_depth.max(depth);
                if f64::from(depth) >= maximum_depth {
                    return (false, max_depth);
                }
            }
        }
        (true, max_depth)
    };
    let bounds: Vec<_> = map
        .components()
        .iter()
        .map(component_depth_bounds)
        .collect();
    let shallow: Vec<_> = bounds.iter().map(|&(is_shallow, _)| is_shallow).collect();
    let mut candidate_indices = Vec::new();
    for (idx, component) in map.components().iter().enumerate() {
        let (is_shallow, max_depth) = bounds[idx];
        if !is_shallow || max_depth < minimum_peak_depth {
            continue;
        }
        if component.left > 0
            && component.top > 0
            && component.right + 1 < image.width()
            && component.bottom + 1 < image.height()
            && !is_leaf_edge_strip(component, image.width(), image.height())
        {
            candidate_indices.push(idx);
        }
    }
    let preserved = if candidate_indices.is_empty() {
        BinaryImage::new(image.width(), image.height())
    } else {
        let widths = map.maximum_inscribed_radius_squared(&marks);
        let mut keep = vec![false; map.components().len() + 1];
        for idx in candidate_indices {
            let component = &map.components()[idx];
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            let minor = width.min(height);
            if minor.saturating_mul(8) < width.max(height) {
                keep[component.label as usize] =
                    inline_rule(&map, component, image, paper, bounds[idx].1);
                continue;
            }
            if (widths[component.label as usize] as usize).saturating_mul(64)
                > minor.saturating_mul(minor)
            {
                continue;
            }
            let belongs = |x, y| map.label_at(x, y) == component.label;
            let curved = (component.top..=component.bottom)
                .flat_map(|y| (component.left..=component.right).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    belongs(x, y)
                        && belongs(x - 1, y) != belongs(x + 1, y)
                        && belongs(x, y - 1) != belongs(x, y + 1)
                })
                .count();
            if curved.saturating_mul(2) >= width.saturating_add(height)
                && has_continuous_faint_core(&map, component, image, paper)
            {
                keep[component.label as usize] = true;
            }
        }
        map.retain(|component| keep[component.label as usize])
    };
    split(&map, &shallow, preserved)
}

/// Straight underlines have no corners. Require a narrow, uninterrupted core
/// between lines of dark print. Pale bridges between separate glyphs and
/// scanner rails in an empty margin are not evidence of a pencil stroke.
fn inline_rule(
    map: &ComponentMap,
    component: &Component,
    image: &GrayImage,
    paper: u8,
    peak: u8,
) -> bool {
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    if peak < 35 || width.min(height) > 6 || width.max(height) < 32 {
        return false;
    }
    let horizontal = width > height;
    let (start, end, low, high, limit) = if horizontal {
        (
            component.left,
            component.right,
            component.top,
            component.bottom,
            image.height(),
        )
    } else {
        (
            component.top,
            component.bottom,
            component.left,
            component.right,
            image.width(),
        )
    };
    let point = |along, across| {
        if horizontal {
            (along, across)
        } else {
            (across, along)
        }
    };
    let depth = peak - peak / 3;
    // Resampling can leave a low-contrast fringe at either endpoint.
    let continuous = (start + 1..end).all(|along| {
        (low..=high).any(|across| {
            let (x, y) = point(along, across);
            map.label_at(x, y) == component.label && paper.saturating_sub(image.get(x, y)) >= depth
        })
    });
    let print = |mut band: std::ops::Range<usize>| {
        band.any(|across| {
            (start..=end).any(|along| {
                let (x, y) = point(along, across);
                paper.saturating_sub(image.get(x, y)) >= 100
            })
        })
    };
    continuous && print(low.saturating_sub(32)..low) && print(high + 1..(high + 33).min(limit))
}

/// Rejects shallow 2D blobs formed by blurred reverse-side glyphs touching only
/// through pale halos: sparse 1D curves (pencil strokes, underlines, rings) stay
/// below 16% bounding-box fill, and crisp recto pencil handwriting keeps sharp
/// 3x3 edge contrast (`p90_contrast >= p90_depth`) with light fill (< 24%).
/// Verso show-through word blobs fill >= 16% of their box, soften across the
/// paper (`p90_contrast < p90_depth`, or dense >= 24% fill), and shatter into
/// three or more separate core pieces at 65% of their 90th-percentile depth.
fn has_continuous_faint_core(
    map: &ComponentMap,
    component: &Component,
    image: &GrayImage,
    paper: u8,
) -> bool {
    let cw = component.right - component.left + 1;
    let ch = component.bottom - component.top + 1;
    let box_area = cw.saturating_mul(ch);
    if component.area < 80 || component.area.saturating_mul(100) < box_area.saturating_mul(16) {
        return true;
    }
    let dense_blob = component.area.saturating_mul(100) >= box_area.saturating_mul(24);
    let mut depths = Vec::with_capacity(component.area);
    let mut contrasts = if dense_blob {
        Vec::new()
    } else {
        Vec::with_capacity(component.area)
    };
    let max_x = image.width().saturating_sub(1);
    let max_y = image.height().saturating_sub(1);
    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if map.label_at(x, y) == component.label {
                depths.push(paper.saturating_sub(image.get(x, y)));
                if !dense_blob {
                    let mut lo = u8::MAX;
                    let mut hi = 0u8;
                    for ny in y.saturating_sub(1)..=(y + 1).min(max_y) {
                        for nx in x.saturating_sub(1)..=(x + 1).min(max_x) {
                            let v = image.get(nx, ny);
                            lo = lo.min(v);
                            hi = hi.max(v);
                        }
                    }
                    contrasts.push(hi.saturating_sub(lo));
                }
            }
        }
    }
    if depths.len() < 12 {
        return true;
    }
    depths.sort_unstable();
    let p90 = depths[depths.len().saturating_mul(9) / 10];
    if !dense_blob {
        contrasts.sort_unstable();
        let p90_contrast = contrasts[contrasts.len().saturating_mul(9) / 10];
        if p90_contrast >= p90 {
            return true;
        }
    }
    let cutoff = ((f64::from(p90) * 0.65).round() as u8).max(BLANK_EDGE_DIFFERENCE);
    let mut core = BinaryImage::new(cw, ch);
    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if map.label_at(x, y) == component.label
                && paper.saturating_sub(image.get(x, y)) >= cutoff
            {
                core.set(x - component.left, y - component.top, true);
            }
        }
    }
    let pieces = ComponentMap::from_binary(&core);
    let mut total_core = 0usize;
    let mut largest_piece = 0usize;
    let mut significant_pieces = 0usize;
    for piece in pieces.components() {
        total_core = total_core.saturating_add(piece.area);
        largest_piece = largest_piece.max(piece.area);
        if piece.area >= 3 {
            significant_pieces += 1;
        }
    }
    if total_core == 0 {
        return false;
    }
    let dominant_share = largest_piece as f64 / total_core as f64;
    let fragmented = (significant_pieces >= 3 && dominant_share < 0.80)
        || (dense_blob && significant_pieces >= 4 && dominant_share < 0.88);
    !fragmented
}

/// Fraction of a mark's deepest pixel that a pixel must reach to print. Half
/// (the midpoint between paper and the darkest pixel) breaks handwriting into
/// fragments: on the owner's pencil note the darkest pixels are sparse and the
/// letters vanish. A third keeps the letter shapes, and the printed area stays
/// within the source's dark core (3,630 pixels against 3,963 pixels at
/// least 20 levels below paper). It is the threshold of the round-1 core; the
/// connecting path below restores the strokes it splits.
const CORE_DEPTH_FRACTION: f64 = 1.0 / 3.0;

/// Splits one census of faint-stroke candidates into the `preserved` footprint
/// and the `shallow` components that were not preserved. `shallow` is indexed
/// by component label minus one.
pub(crate) fn split(
    map: &ComponentMap,
    shallow: &[bool],
    preserved: BinaryImage,
) -> [Option<BinaryImage>; 2] {
    let rejected = map
        .retain(|component| shallow[component.label as usize - 1])
        .subtract(&preserved);
    [preserved, rejected].map(|mask| (mask.count_black() > 0).then_some(mask))
}

/// Keeps, within each component of a page's `strokes` footprint on that page's
/// gray, the pixels whose depth below the page's paper reaches a third of that
/// component's deepest pixel, and joins the core pieces of each component
/// through the footprint.
pub(crate) fn printed_core(strokes: &BinaryImage, gray: &GrayImage) -> BinaryImage {
    let paper = grayscale_percentile(gray, 0.7);
    let width = gray.width();
    let height = gray.height();
    debug_assert_eq!((strokes.width(), strokes.height()), (width, height));
    let map = ComponentMap::from_binary(strokes);
    let mut deepest = vec![0u8; map.components().len() + 1];
    map.for_each_run(|y, start, end, label| {
        let gray_row = gray.row(y);
        let target = &mut deepest[label as usize];
        let mut best = *target;
        for &px in &gray_row[start..end] {
            let depth = paper.saturating_sub(px);
            if depth > best {
                best = depth;
            }
        }
        *target = best;
    });
    let mut core = BinaryImage::new(width, height);
    map.for_each_run(|y, start, end, label| {
        let gray_row = gray.row(y);
        let threshold = CORE_DEPTH_FRACTION * f64::from(deepest[label as usize]);
        for (x, &px) in gray_row[start..end].iter().enumerate() {
            if f64::from(paper.saturating_sub(px)) >= threshold {
                core.set(start + x, y, true);
            }
        }
    });
    join_split_cores(strokes, &map, core, gray, paper)
}

/// Joins the core pieces of the footprint components whose core is split. A
/// component whose core is one piece needs no join: the core lies in one
/// 8-connected piece, every core edge outweighs every edge that touches a
/// shallower pixel, so the maximum spanning forest keeps only core pixels. The
/// join is built per split component, over that component's pixels alone.
fn join_split_cores(
    footprint: &BinaryImage,
    map: &ComponentMap,
    mut core: BinaryImage,
    gray: &GrayImage,
    paper: u8,
) -> BinaryImage {
    let width = footprint.width();
    let core_map = ComponentMap::from_binary(&core);
    let mut pieces = vec![0u32; map.components().len() + 1];
    for piece in core_map.components() {
        // The piece's top row always holds one of its pixels.
        let x = (piece.left..=piece.right)
            .find(|&x| core_map.label_at(x, piece.top) == piece.label)
            .expect("a component's top row holds one of its pixels");
        pieces[map.label_at(x, piece.top) as usize] += 1;
    }
    let mut pixels = Vec::new();
    map.for_each_run(|y, start, end, label| {
        if pieces[label as usize] > 1 {
            let row_off = y * width;
            for x in start..end {
                pixels.push(row_off + x);
            }
        }
    });
    if pixels.is_empty() {
        return core;
    }
    let pruned = prune_non_core_branches(&pixels, width, &core, gray, paper);
    for (node, &pixel) in pixels.iter().enumerate() {
        if !pruned[node] {
            core.set(pixel % width, pixel / width, true);
        }
    }
    core
}

/// Kruskal's algorithm builds the maximum spanning forest of the footprint
/// `pixels` (raster-ordered, 8-connected per component), where an edge is as
/// deep as its shallower end. Repeatedly removing the non-core leaves keeps
/// only the paths between core pixels, so the surviving nodes are the darkest
/// connections that rejoin each split core. Returns the pruned flag per node.
fn prune_non_core_branches(
    pixels: &[usize],
    width: usize,
    core: &BinaryImage,
    gray: &GrayImage,
    paper: u8,
) -> Vec<bool> {
    let is_core = |node: usize| core.get(pixels[node] % width, pixels[node] / width);
    let pixel_depths: Vec<u8> = pixels
        .iter()
        .map(|&pixel| paper.saturating_sub(gray.get(pixel % width, pixel / width)))
        .collect();
    let mut edges = Vec::new();
    for (node, &pixel) in pixels.iter().enumerate() {
        let (x, y) = (pixel % width, pixel / width);
        for (dx, dy) in [(1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (Some(nx), Some(ny)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) else {
                continue;
            };
            if nx >= width || ny >= core.height() {
                continue;
            }
            let neighbour = ny * width + nx;
            if let Ok(other) = pixels.binary_search(&neighbour) {
                let depth = pixel_depths[node].min(pixel_depths[other]);
                edges.push((depth, node as u32, other as u32));
            }
        }
    }
    edges.sort_unstable_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then((left.1, left.2).cmp(&(right.1, right.2)))
    });
    let mut parents: Vec<u32> = (0..pixels.len() as u32).collect();
    let mut tree = vec![Vec::new(); pixels.len()];
    for &(_, left, right) in &edges {
        if find(&mut parents, left) != find(&mut parents, right) {
            union(&mut parents, left, right);
            tree[left as usize].push(right as usize);
            tree[right as usize].push(left as usize);
        }
    }
    let mut degree: Vec<usize> = tree.iter().map(Vec::len).collect();
    let mut pruned = vec![false; pixels.len()];
    let mut leaves: Vec<usize> = (0..pixels.len())
        .filter(|&node| !is_core(node) && degree[node] <= 1)
        .collect();
    while let Some(node) = leaves.pop() {
        if pruned[node] {
            continue;
        }
        pruned[node] = true;
        for &next in &tree[node] {
            if !pruned[next] {
                degree[next] -= 1;
                if !is_core(next) && degree[next] <= 1 {
                    leaves.push(next);
                }
            }
        }
    }
    pruned
}

fn find(parents: &mut [u32], node: u32) -> u32 {
    let mut root = node;
    while parents[root as usize] != root {
        root = parents[root as usize];
    }
    let mut current = node;
    while parents[current as usize] != root {
        let next = parents[current as usize];
        parents[current as usize] = root;
        current = next;
    }
    root
}

fn union(parents: &mut [u32], left: u32, right: u32) {
    let (left_root, right_root) = (find(parents, left), find(parents, right));
    if left_root != right_root {
        parents[right_root.max(left_root) as usize] = right_root.min(left_root);
    }
}

#[cfg(test)]
mod tests {
    use super::printed_core;
    use crate::mode_select::{faint_stroke_masks, luminance_evidence};
    use scan_primitives::{BinaryImage, ComponentMap, GrayImage};

    /// Paper at 224 with a diagonal pencil line: its centre pixels reach 161 and
    /// the pixels one step off the centre sit at 205, paper-tinted but shallower
    /// than a third of the centre's depth. A 4x4 dark speck sits apart from the
    /// line. A dark printed bar sets the page's ink depth, so the pencil counts
    /// as faint.
    fn pencil_page() -> GrayImage {
        let mut image = GrayImage::new(120, 120, 224);
        for y in 5..10 {
            for x in 60..100 {
                image.set(x, y, 30);
            }
        }
        for i in 10..110 {
            image.set(i, i, 161);
            image.set(i + 1, i, 205);
            image.set(i, i + 1, 205);
        }
        for y in 20..24 {
            for x in 80..84 {
                image.set(x, y, 154);
            }
        }
        image
    }

    /// `pencil_page` with a lighter middle: along the diagonal, the centre
    /// pixels for i in 40..70 read 205 instead of 161. Their flanks are already
    /// paper-tinted, so the middle drops out of the core while the footprint
    /// still runs through it and joins the two darker ends.
    fn lighter_middle_page() -> GrayImage {
        let mut image = GrayImage::new(120, 120, 224);
        for y in 5..10 {
            for x in 60..100 {
                image.set(x, y, 30);
            }
        }
        for i in 10..110 {
            image.set(i, i, if (40..70).contains(&i) { 205 } else { 161 });
            image.set(i + 1, i, 205);
            image.set(i, i + 1, 205);
        }
        image
    }

    fn component_count(mask: &BinaryImage) -> usize {
        ComponentMap::from_binary(mask).components().len()
    }

    #[test]
    fn faint_stroke_prints_its_core_and_a_speck_is_not_preserved() {
        let image = pencil_page();
        let [preserved, _] = faint_stroke_masks(&image, luminance_evidence(&image));
        let preserved = preserved.expect("the pencil line is a preserved faint stroke");
        assert!((80..84).all(|x| (20..24).all(|y| !preserved.get(x, y))));

        let printed = printed_core(&preserved, &image);
        let black: Vec<(usize, usize)> = (0..120)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .filter(|&(x, y)| printed.get(x, y))
            .collect();
        // Only the line's darkest pixels print; the paper-tinted flanks do not.
        assert_eq!(black.len(), 100, "{black:?}");
        assert!(black.iter().all(|&(x, y)| x == y && (10..110).contains(&x)));
    }

    #[test]
    fn faint_stroke_with_a_lighter_middle_prints_one_thinner_component() {
        let image = lighter_middle_page();
        let [preserved, _] = faint_stroke_masks(&image, luminance_evidence(&image));
        let preserved = preserved.expect("the pencil line is a preserved faint stroke");
        assert_eq!(component_count(&preserved), 1);

        let printed = printed_core(&preserved, &image);
        assert_eq!(component_count(&printed), 1, "the middle must stay joined");
        assert!(printed.count_black() < preserved.count_black());
        assert!(printed.get(20, 20) && printed.get(90, 90));
    }

    #[test]
    fn printed_core_without_u32_depth_buffer_matches_reference_at_word_boundaries() {
        let mut image = GrayImage::new(97, 65, 224);
        let mut strokes = BinaryImage::new(97, 65);
        // Component crossing x = 31/32 and x = 63/64 word boundaries with a lighter middle.
        for x in 20..75 {
            let y = 10 + (x - 20) / 2;
            strokes.set(x, y, true);
            strokes.set(x, y + 1, true);
            let center_val = if (36..56).contains(&x) { 205 } else { 150 };
            image.set(x, y, center_val);
            image.set(x, y + 1, 210);
        }
        // Second isolated single-core component.
        for x in 60..68 {
            for y in 48..54 {
                strokes.set(x, y, true);
                image.set(x, y, if x == 63 || x == 64 { 140 } else { 215 });
            }
        }

        let actual = printed_core(&strokes, &image);
        let paper = crate::mode_select::grayscale_percentile(&image, 0.7);
        let width = image.width();
        let gray = &image;
        let depths: Vec<u32> = (0..gray.height())
            .flat_map(|y| (0..width).map(move |x| u32::from(paper.saturating_sub(gray.get(x, y)))))
            .collect();
        let map = ComponentMap::from_binary(&strokes);
        let deepest = map.maximum_values_by_component(&depths);
        let expected_core = BinaryImage::from_fn_parallel(width, image.height(), |x, y| {
            strokes.get(x, y)
                && f64::from(depths[y * width + x])
                    >= super::CORE_DEPTH_FRACTION * f64::from(deepest[map.label_at(x, y) as usize])
        });
        let expected = super::join_split_cores(&strokes, &map, expected_core, &image, paper);
        assert_eq!(actual, expected);
        assert_eq!(component_count(&actual), 2);
    }

    #[test]
    fn a_pencil_core_between_lines_is_distinct_from_a_rail_or_bridged_glyphs() {
        let mut image = GrayImage::new(240, 180, 250);
        for top in [40, 80] {
            for y in top..top + 10 {
                for x in (20..210).filter(|x| x % 12 < 6) {
                    image.set(x, y, 30);
                }
            }
        }
        for x in 30..200 {
            image.set(x, 60, 205);
            image.set(x, 70, if x % 12 < 6 { 205 } else { 235 });
            image.set(x, 150, 205);
        }
        let [preserved, _] = faint_stroke_masks(&image, luminance_evidence(&image));
        let kept = preserved.unwrap();
        for x in 30..200 {
            assert!(kept.get(x, 60));
            assert!(!kept.get(x, 70));
            assert!(!kept.get(x, 150));
        }
    }

    #[test]
    fn halo_merged_verso_glyph_cluster_is_not_preserved_as_faint_stroke() {
        let mut image = GrayImage::new(220, 140, 250);
        // Dark recto text line to establish realistic ink/paper mode separation.
        for y in 12..26 {
            for x in 20..190 {
                if (x / 6) % 2 == 0 {
                    image.set(x, y, 30);
                }
            }
        }
        // Blurred reverse-side show-through word: 4 separate glyph cores (depth 40)
        // joined only through a pale blurred halo (depth 16) so the whole word forms
        // one wiggly shallow component.
        for y in 66..88 {
            for x in 36..148 {
                if y == 74 || y == 75 || (x % 14 < 8 && (y - 66 + x % 5) % 4 != 0) {
                    image.set(x, y, 234); // depth 16 halo bridge
                }
            }
        }
        for gx in [40usize, 68, 96, 124] {
            for y in 68..85 {
                for x in gx..gx + 10 {
                    if x < gx + 3 || y < 71 || (75..78).contains(&y) {
                        image.set(x, y, 210); // depth 40 separate glyph cores
                    }
                }
            }
        }
        let [preserved, rejected] = faint_stroke_masks(&image, luminance_evidence(&image));
        assert!(
            preserved
                .as_ref()
                .is_none_or(|mask| { (64..92).all(|y| (32..152).all(|x| !mask.get(x, y))) }),
            "halo-merged multi-glyph show-through cluster must not be preserved as a faint stroke"
        );
        assert!(
            rejected
                .as_ref()
                .is_some_and(|mask| (64..92).any(|y| (32..152).any(|x| mask.get(x, y)))),
            "rejected shallow mask should classify the show-through cluster"
        );
    }

    #[test]
    fn tiny_faint_ring_with_uneven_pressure_is_preserved() {
        let mut image = GrayImage::new(140, 120, 250);
        // Dark recto text line to establish realistic ink/paper mode separation.
        for y in 10..24 {
            for x in 15..125 {
                if (x / 5) % 2 == 0 {
                    image.set(x, y, 30);
                }
            }
        }
        // Small radius-4 pencil ring (area ~32 px, >24% box fill) with 4 darker
        // cardinal pressure arcs (depth 45) joined by lighter diagonal arcs (depth 18).
        let (cx, cy) = (70isize, 70isize);
        for y in 64isize..=76 {
            for x in 64isize..=76 {
                let d2 = (x - cx) * (x - cx) + (y - cy) * (y - cy);
                if (12..=20).contains(&d2) {
                    let cardinal = (x - cx).abs() <= 1 || (y - cy).abs() <= 1;
                    image.set(x as usize, y as usize, if cardinal { 205 } else { 232 });
                }
            }
        }
        let [preserved, _] = faint_stroke_masks(&image, luminance_evidence(&image));
        assert!(
            preserved
                .as_ref()
                .is_some_and(|mask| (64..=76).any(|y| (64..=76).any(|x| mask.get(x, y)))),
            "tiny uneven-pressure faint ring must stay preserved"
        );
    }

    #[test]
    fn ghost_reverse_side_show_through_is_not_preserved_as_faint_stroke() {
        // Simulates a printed Arabic page (paper 242, dark ink 60, mode_distance ~143)
        // with a ghost reverse-side show-through numeral/pencil mark whose deepest
        // pixels sit only 16-21 levels below paper.
        let mut image = GrayImage::new(200, 180, 242);
        for row in 0..4 {
            let y0 = 14 + row * 12;
            for x in 20..180 {
                if (x / 5) % 2 == 0 {
                    for y in y0..y0 + 7 {
                        image.set(x, y, 60);
                    }
                }
            }
        }
        // Small curved show-through numeral (area ~60 px, max depth 20 below paper).
        for i in 0..24 {
            let x = 60 + i / 2;
            let y = 110 + i;
            image.set(x, y, 222);
            image.set(x + 1, y, 226);
            image.set(x, y + 1, 228);
        }
        let [preserved, rejected] = faint_stroke_masks(&image, luminance_evidence(&image));
        assert!(
            preserved
                .as_ref()
                .is_none_or(|mask| (105..145).all(|y| (50..90).all(|x| !mask.get(x, y)))),
            "ghost reverse-side show-through below peak-depth floor must not be preserved"
        );
        assert!(
            rejected
                .as_ref()
                .is_some_and(|mask| (105..145).any(|y| (50..90).any(|x| mask.get(x, y)))),
            "ghost reverse-side show-through should land in the rejected shallow mask"
        );
    }
}
