//! Dark-side edge structure that keeps a blank-looking leaf from being erased:
//! standalone glyphs, short aligned text, and not a column of crease fragments.

use crate::edge_artifacts::{horizontal_rails_for_blankness, side_edge_rails_with_map};
use crate::engine::edge_band::measured_rail_mask;
use crate::mode_select::{BLANK_EDGE_BAND_FRACTION, BLANK_EDGE_DIFFERENCE};
use scan_primitives::{BinaryImage, Component, ComponentMap, GrayImage};

/// A scanner rail explains its strip only. A connected remainder must
/// still be considered even when the entire component hugs the edge.
fn without_rails(ink: &BinaryImage) -> ComponentMap {
    let (w, h) = (ink.width(), ink.height());
    let map = ComponentMap::from_binary(ink);
    let sides = side_edge_rails_with_map(w, h, &map, None).0;
    let ends = horizontal_rails_for_blankness(w, h, &map);
    let body = measured_rail_mask(&map, &sides, &ends);
    match body {
        Some(mask) => ComponentMap::from_binary(&ink.subtract(&mask)),
        None => map,
    }
}

/// Global coverage is intentionally not sufficient to erase a page: a short
/// word or page number can occupy less than the blank-coverage hysteresis. This
/// retains compact, connected dark-side edge structures while ignoring
/// isolated sensor noise. It is relative to neighbouring pixels, so changing
/// the paper from light gray to dark gray does not change the verdict.
pub(crate) fn has_coherent_edge_structure(image: &GrayImage) -> bool {
    let mut edges = BinaryImage::new(image.width(), image.height());
    for y in 0..image.height() {
        for x in 0..image.width() {
            let value = image.get(x, y);
            let neighbors = [(x > 0).then(|| (x - 1, y)), (y > 0).then(|| (x, y - 1))];
            for (neighbor_x, neighbor_y) in neighbors.into_iter().flatten() {
                let neighbor = image.get(neighbor_x, neighbor_y);
                if value.abs_diff(neighbor) >= BLANK_EDGE_DIFFERENCE {
                    if value <= neighbor {
                        edges.set(x, y, true);
                    } else {
                        edges.set(neighbor_x, neighbor_y, true);
                    }
                }
            }
        }
    }

    let minimum_height = ((image.height() as f64 * 0.003).round() as usize).clamp(2, 6);
    let minimum_area = minimum_height.saturating_mul(3);
    let maximum_width = (image.width() / 5).max(1);
    let maximum_height = (image.height() / 5).max(1);
    let components = without_rails(&edges);
    let candidates = components
        .components()
        .iter()
        .filter(|component| {
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            let border_attached = component.left == 0
                || component.top == 0
                || component.right + 1 == image.width()
                || component.bottom + 1 == image.height();
            !border_attached
                && width >= 2
                && height >= minimum_height
                && width <= maximum_width
                && height <= maximum_height
                && component.area >= minimum_area
        })
        .collect::<Vec<_>>();

    // A fold crease breaks into short line fragments stacked along one column,
    // and each fragment can pass as a standalone mark. Faint line fragments
    // whose column run exceeds maximum_height are one crease, not marks, but
    // only when that column also holds a fragment at least half as tall as
    // maximum_height. Measured creases include such a long fragment (275-280 px
    // on a 2184 px page), while stacked light strokes are all short. Dark rules
    // keep their print because only faint fragments are exempt. Glyph shapes
    // (numerals are at most about 3:1) never count as lines, so stacked numerals
    // keep their standalone mark.
    let is_line = |component: &Component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        height >= width.saturating_mul(4)
    };
    // Faint means the mean luminance of the fragment's bounding box stays
    // within a quarter of the paper's: measured crease fragments average 15-32
    // levels below paper 219-228, and a printed vertical rule, even thin and
    // blurred at analysis scale, averages darker. A thin dark line slanted by
    // several degrees can average lighter because its box holds more paper,
    // but its fragments then shift sideways and do not stack in one column
    // band, so they keep their standalone marks.
    let paper = crate::mode_select::grayscale_percentile(image, 0.7);
    let is_faint = |component: &Component| {
        let mut luminance_sum = 0usize;
        let mut area = 0usize;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                luminance_sum += usize::from(image.get(x, y));
                area += 1;
            }
        }
        4 * luminance_sum >= 3 * usize::from(paper) * area
    };
    let lines = candidates
        .iter()
        .filter(|component| is_line(component))
        .collect::<Vec<_>>();
    let column_line_heights = |component: &Component| {
        lines
            .iter()
            .filter(|other| other.left <= component.right && component.left <= other.right)
            .map(|other| other.bottom - other.top + 1)
            .collect::<Vec<_>>()
    };
    let is_crease_fragment = |component: &Component| {
        is_line(component) && is_faint(component) && {
            let heights = column_line_heights(component);
            heights.iter().sum::<usize>() > maximum_height
                && heights.iter().any(|&height| height >= maximum_height / 2)
        }
    };

    // Preserve larger standalone marks and short aligned text. Isolated
    // sensor noise still lacks their scale or neighbouring baseline.
    let inset_x = (image.width() as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;
    let inset_y = (image.height() as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;
    let min_horizontal_rule = (image.width() / 12).max(24);
    let min_short_rule = (image.width() / 36).max(24);
    let min_vertical_rule = (image.height() / 12).max(24);
    let component_is_faint = |component: &Component| {
        let mut luminance_sum = 0usize;
        let mut count = 0usize;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if components.label_at(x, y) == component.label {
                    luminance_sum += usize::from(image.get(x, y));
                    count += 1;
                }
            }
        }
        count == 0 || 4 * luminance_sum >= 3 * usize::from(paper) * count
    };
    // A single printed rule or underline inside the page interior exceeds the
    // glyph width/aspect caps above, yet is genuine dark ink rather than a
    // scanner edge bar, dust speck, or faint fold crease.
    if components.components().iter().any(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let border_attached = component.left == 0
            || component.top == 0
            || component.right + 1 == image.width()
            || component.bottom + 1 == image.height();
        if border_attached {
            return false;
        }
        let horizontal_rule = component.top >= inset_y
            && component.bottom < image.height().saturating_sub(inset_y)
            && width >= height.saturating_mul(4)
            && component.area >= width
            // Short separators need ink across the box, away from both
            // side margins. Keep the existing allowance for long rules.
            && (width >= min_horizontal_rule
                || (width >= min_short_rule
                    && width >= height.saturating_mul(8)
                    && component.left >= inset_x
                    && component.right < image.width().saturating_sub(inset_x)
                    && !is_faint(component)));
        let vertical_rule = component.left >= inset_x
            && component.right < image.width().saturating_sub(inset_x)
            && height >= min_vertical_rule
            && height >= width.saturating_mul(4)
            && component.area >= height;
        (horizontal_rule || vertical_rule) && !component_is_faint(component)
    }) {
        return true;
    }

    if candidates.iter().any(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let large_mark = height >= minimum_height.saturating_mul(3)
            && component.area >= minimum_area.saturating_mul(2)
            && width.saturating_mul(8) >= height
            && height.saturating_mul(8) >= width;
        // A solitary folio numeral (e.g. "1") or tiny sign on an otherwise empty
        // page can be smaller than 3*minimum_height while still larger than dust
        // specks (~5x5) and carrying clear ink contrast below paper.
        let compact_mark = !large_mark
            && height >= 8
            && width <= height.saturating_mul(3)
            && height <= width.saturating_mul(6)
            && {
                let mut luminance_sum = 0usize;
                let mut count = 0usize;
                for y in component.top..=component.bottom {
                    for x in component.left..=component.right {
                        if components.label_at(x, y) == component.label {
                            luminance_sum += usize::from(image.get(x, y));
                            count += 1;
                        }
                    }
                }
                count > 0 && luminance_sum + 24 * count <= usize::from(paper) * count
            };
        (large_mark || compact_mark) && !is_crease_fragment(component)
    }) {
        return true;
    }

    candidates.iter().enumerate().any(|(index, left)| {
        candidates.iter().skip(index + 1).any(|right| {
            let left_height = left.bottom - left.top + 1;
            let right_height = right.bottom - right.top + 1;
            let maximum_glyph_height = left_height.max(right_height);
            let minimum_glyph_height = left_height.min(right_height);
            let left_center = left.top + left_height / 2;
            let right_center = right.top + right_height / 2;
            let vertical_offset = left_center.abs_diff(right_center);
            let horizontal_gap = if left.right < right.left {
                right.left - left.right - 1
            } else if right.right < left.left {
                left.left - right.right - 1
            } else {
                return false;
            };
            maximum_glyph_height <= minimum_glyph_height.saturating_mul(2)
                && vertical_offset <= maximum_glyph_height / 2
                && horizontal_gap <= maximum_glyph_height.saturating_mul(4)
        })
    })
}

/// Returns whether a blank-looking leaf contains any unexplained locally
/// contrasted mark — including tiny printed signs (e.g. 2x5 px) or very faint
/// pencil strokes — that is not explained as paper grain, a scanner/fold side
/// rail, an outer-edge scanner bar, or a faint fold crease.
///
/// Called only after fast luminance/blank heuristics nominate a leaf as
/// probably blank, so normal printed pages pay zero cost.
pub(crate) fn has_unexplained_source_mark(
    image: &GrayImage,
    acquisition: Option<&BinaryImage>,
) -> bool {
    let (width, height) = (image.width(), image.height());
    if width < 8 || height < 8 {
        return false;
    }
    const TILE: usize = 32;
    let tiles_x = width.div_ceil(TILE);
    let tiles_y = height.div_ceil(TILE);
    let mut tile_p50 = vec![255u8; tiles_x * tiles_y];
    let mut interior_noise = Vec::with_capacity(tiles_x * tiles_y);
    let mut all_noise = Vec::with_capacity(tiles_x * tiles_y);
    let mut hist = [0u32; 256];

    for ty in 0..tiles_y {
        let y0 = ty * TILE;
        let y1 = (y0 + TILE).min(height);
        for tx in 0..tiles_x {
            let x0 = tx * TILE;
            let x1 = (x0 + TILE).min(width);
            hist.fill(0);
            let mut count = 0u32;
            for y in y0..y1 {
                for &v in &image.row(y)[x0..x1] {
                    hist[usize::from(v)] += 1;
                    count += 1;
                }
            }
            let pct = |num: u32, den: u32| -> u8 {
                let target = (count * num).div_ceil(den).max(1);
                let mut acc = 0u32;
                for (level, &c) in hist.iter().enumerate() {
                    acc += c;
                    if acc >= target {
                        return level as u8;
                    }
                }
                255
            };
            let p10 = pct(1, 10);
            let p50 = pct(1, 2);
            let p90 = pct(9, 10);
            tile_p50[ty * tiles_x + tx] = p50;
            let half_span = p90.saturating_sub(p10) / 2;
            all_noise.push(half_span);
            if tiles_x > 2
                && tiles_y > 2
                && tx > 0
                && tx + 1 < tiles_x
                && ty > 0
                && ty + 1 < tiles_y
            {
                interior_noise.push(half_span);
            }
        }
    }
    let noise_pool = if interior_noise.is_empty() {
        &mut all_noise
    } else {
        &mut interior_noise
    };
    noise_pool.sort_unstable();
    let median_noise_half = noise_pool[noise_pool.len() / 2];
    let contrast_floor = median_noise_half
        .saturating_mul(2)
        .saturating_add(4)
        .clamp(10, 28);

    let inset_x = (width as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;
    let inset_y = (height as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;

    let mut dark = BinaryImage::new(width, height);
    let mut dark_count = 0usize;
    for y in 0..height {
        let fy = (y as f64 + 0.5) / TILE as f64 - 0.5;
        let ty0 = fy.floor().clamp(0.0, (tiles_y - 1) as f64) as usize;
        let ty1 = (ty0 + 1).min(tiles_y - 1);
        let wy = (fy - ty0 as f64).clamp(0.0, 1.0);
        let row = image.row(y);
        for (x, &value) in row.iter().enumerate() {
            let fx = (x as f64 + 0.5) / TILE as f64 - 0.5;
            let tx0 = fx.floor().clamp(0.0, (tiles_x - 1) as f64) as usize;
            let tx1 = (tx0 + 1).min(tiles_x - 1);
            let wx = (fx - tx0 as f64).clamp(0.0, 1.0);
            let p00 = f64::from(tile_p50[ty0 * tiles_x + tx0]);
            let p10 = f64::from(tile_p50[ty0 * tiles_x + tx1]);
            let p01 = f64::from(tile_p50[ty1 * tiles_x + tx0]);
            let p11 = f64::from(tile_p50[ty1 * tiles_x + tx1]);
            let top = p00 + (p10 - p00) * wx;
            let bot = p01 + (p11 - p01) * wx;
            let local_paper = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
            if local_paper.saturating_sub(value) >= contrast_floor
                && !acquisition.is_some_and(|mask| {
                    mask.get(
                        (2 * x + 1) * mask.width() / (2 * width),
                        (2 * y + 1) * mask.height() / (2 * height),
                    )
                })
            {
                dark.set(x, y, true);
                dark_count += 1;
            }
        }
    }
    if dark_count < 4 {
        return false;
    }

    // Cropping can use a probable rail. Losing a leaf requires the measured
    // acquisition mask above or a strip physically attached to the frame.
    // Subtract only its body so a touching numeral can still veto blankness.
    let map = ComponentMap::from_binary(&dark);
    let paper = crate::mode_select::grayscale_percentile(image, 0.7);
    // On a wide black bed the outer tiles are themselves black. The local
    // contrast map then starts partway into the bed. Check the original
    // pixels all the way to the frame, never bridge a gap of paper.
    let solid = |xs: std::ops::Range<usize>, mut ys: std::ops::Range<usize>| {
        ys.all(|y| {
            image.row(y)[xs.clone()]
                .iter()
                .all(|&v| paper.saturating_sub(v) >= contrast_floor)
        })
    };
    let mut body = None;
    for c in map.components() {
        let cw = c.right + 1 - c.left;
        let ch = c.bottom + 1 - c.top;
        let horizontal = cw >= 4 * ch
            && ((c.bottom < inset_y && solid(c.left..c.right + 1, 0..c.top))
                || (c.top >= height - inset_y && solid(c.left..c.right + 1, c.bottom + 1..height)));
        let vertical = ch >= 4 * cw
            && ((c.right < inset_x && solid(0..c.left, c.top..c.bottom + 1))
                || (c.left >= width - inset_x && solid(c.right + 1..width, c.top..c.bottom + 1)));
        if horizontal || vertical {
            crate::engine::edge_band::mark_rail_body(
                &map,
                c,
                body.get_or_insert_with(|| BinaryImage::new(width, height)),
            );
        }
    }
    let components = match body {
        Some(mask) => ComponentMap::from_binary(&dark.subtract(&mask)),
        None => map,
    };
    let maximum_height = (height / 5).max(1);
    let min_short_rule = (width / 36).max(24);
    let is_vertical_line = |component: &Component| {
        let cw = component.right - component.left + 1;
        let ch = component.bottom - component.top + 1;
        ch >= cw.saturating_mul(4)
    };
    let box_is_faint = |component: &Component| {
        let mut lum = 0usize;
        let mut area = 0usize;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                lum += usize::from(image.get(x, y));
                area += 1;
            }
        }
        4 * lum >= 3 * usize::from(paper) * area
    };
    let pixels_are_faint = |component: &Component| {
        let mut lum = 0usize;
        let mut count = 0usize;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if components.label_at(x, y) == component.label {
                    lum += usize::from(image.get(x, y));
                    count += 1;
                }
            }
        }
        count == 0 || 4 * lum >= 3 * usize::from(paper) * count
    };
    let vertical_lines: Vec<&Component> = components
        .components()
        .iter()
        .filter(|component| is_vertical_line(component))
        .collect();
    let is_crease_fragment = |component: &Component| {
        is_vertical_line(component) && box_is_faint(component) && {
            let heights: Vec<usize> = vertical_lines
                .iter()
                .filter(|other| other.left <= component.right && component.left <= other.right)
                .map(|other| other.bottom - other.top + 1)
                .collect();
            heights.iter().sum::<usize>() > maximum_height
                && heights.iter().any(|&h| h >= maximum_height / 2)
        }
    };

    components.components().iter().any(|component| {
        let cw = component.right - component.left + 1;
        let ch = component.bottom - component.top + 1;
        // Ignore single-pixel / 2-pixel impulse noise only.
        if component.area < 4 || (cw < 2 && ch < 4) || (ch < 2 && cw < 4) {
            return false;
        }
        // Explained faint horizontal or vertical fold creases.
        let faint_horizontal_crease =
            cw >= ch.saturating_mul(4) && cw >= min_short_rule && pixels_are_faint(component);
        if faint_horizontal_crease || is_crease_fragment(component) {
            return false;
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use crate::mode_select::is_blank_scan_candidate;
    use scan_primitives::GrayImage;

    #[test]
    fn a_digit_touching_a_rail_vetoes_blankness() {
        for side in 0..4 {
            let mut gray = GrayImage::new(600, 600, 255);
            let point = |x, y| match side {
                0 => (x, y),
                1 => (599 - x, y),
                2 => (y, x),
                _ => (y, 599 - x),
            };
            for y in 0..600 {
                for x in 0..3 {
                    let (u, v) = point(x, y);
                    gray.set(u, v, 0);
                }
            }
            assert!(
                !super::has_unexplained_source_mark(&gray, None),
                "rail {side}"
            );
            for y in 300..314 {
                for x in 3..14 {
                    if y == 300 || (x >= 6 && (!(8..12).contains(&x) || y >= 312)) {
                        let (u, v) = point(x, y);
                        gray.set(u, v, 0);
                    }
                }
            }
            assert!(
                super::has_unexplained_source_mark(&gray, None),
                "digit {side}"
            );
            assert!(super::has_coherent_edge_structure(&gray), "contour {side}");
        }
    }

    #[test]
    fn a_rule_with_stacked_numerals_beside_it_is_not_a_blank_candidate() {
        let mut gray = GrayImage::new(620, 877, 232);
        for y in 200..350 {
            for x in 300..308 {
                gray.set(x, y, 60);
            }
        }
        for top in [20, 60, 100] {
            for y in top..top + 12 {
                for x in 304..312 {
                    gray.set(x, y, 60);
                }
            }
        }
        assert!(!is_blank_scan_candidate(&gray, None));
    }

    fn fill(gray: &mut GrayImage, left: usize, top: usize, right: usize, bottom: usize, value: u8) {
        for y in top..bottom {
            for x in left..right {
                gray.set(x, y, value);
            }
        }
    }

    #[test]
    fn a_dark_dashed_rule_is_not_a_blank_candidate() {
        // A printed rule blurred toward gray at analysis scale is still far
        // darker than a crease (a crease sits about 30 levels below paper).
        for ink in [60, 140] {
            let mut gray = GrayImage::new(620, 877, 232);
            for top in (40..800).step_by(40) {
                fill(&mut gray, 300, top, 304, top + 32, ink);
            }
            assert!(!is_blank_scan_candidate(&gray, None), "ink {ink}");
        }
    }

    #[test]
    fn a_dark_rule_cut_into_short_pieces_is_not_a_blank_candidate() {
        let mut gray = GrayImage::new(620, 877, 232);
        for top in (100..400).step_by(36) {
            fill(&mut gray, 300, top, 304, top + 32, 60);
        }
        assert!(!is_blank_scan_candidate(&gray, None));

        let mut thick = GrayImage::new(620, 877, 232);
        for top in [100, 170, 240] {
            fill(&mut thick, 300, top, 308, top + 60, 60);
        }
        assert!(!is_blank_scan_candidate(&thick, None));
    }

    #[test]
    fn a_column_of_narrow_dark_strokes_is_not_a_blank_candidate() {
        let mut gray = GrayImage::new(620, 877, 232);
        for index in 0..14 {
            let top = 60 + index * 40;
            fill(&mut gray, 300, top, 302, top + 16, 60);
        }
        assert!(!is_blank_scan_candidate(&gray, None));

        let mut bars = GrayImage::new(620, 877, 232);
        for index in 0..14 {
            let top = 60 + index * 40;
            fill(&mut bars, 300, top, 303, top + 20, 60);
        }
        assert!(!is_blank_scan_candidate(&bars, None));
    }

    #[test]
    fn a_column_of_light_tally_strokes_is_not_a_blank_candidate() {
        // Fourteen light upright strokes stacked at 40 px pitch: faint and
        // column-stacked like a crease, but no fragment is long.
        let mut gray = GrayImage::new(620, 877, 232);
        for index in 0..14 {
            let top = 60 + index * 40;
            fill(&mut gray, 300, top, 302, top + 16, 190);
        }
        assert!(
            !is_blank_scan_candidate(&gray, None),
            "light tally strokes were erased as a fold crease",
        );
    }

    #[test]
    fn a_fold_crease_broken_into_line_fragments_is_a_blank_candidate() {
        let mut gray = GrayImage::new(620, 877, 236);
        for index in 0..8 {
            for y in 40 + index * 60..40 + index * 60 + 32 {
                for x in 300..304 {
                    gray.set(x, y, 206);
                }
            }
        }
        // Measured creases also carry one long fragment, about a seventh of the page.
        fill(&mut gray, 300, 560, 304, 680, 206);
        assert!(
            is_blank_scan_candidate(&gray, None),
            "a fold crease was read as structure",
        );
    }

    #[test]
    fn single_interior_printed_rule_is_preserved_in_color_and_auto_cleanup() {
        use crate::engine::render::{clean_page, clean_page_with_color, CleanupRaster};
        use crate::io::png::RgbImage;
        use crate::{CleanupOptions, LayoutMode, OutputMode};

        // Single interior horizontal black rule in explicit Color mode with crop off.
        let mut color = RgbImage::new(600, 800, [255, 255, 255]);
        let mut gray = GrayImage::new(600, 800, 255);
        for y in 360..362 {
            for x in 80..=520 {
                color.set(x, y, [0, 0, 0]);
                gray.set(x, y, 0);
            }
        }
        assert!(!is_blank_scan_candidate(&gray, Some(&color)));
        for crop_content in [false, true] {
            let color_options = CleanupOptions {
                dpi: 150.0,
                source_dpi: Some(150.0),
                layout: LayoutMode::Single,
                output_mode: OutputMode::Color,
                crop_content,
                match_page_size: false,
                normalize_illumination: false,
                despeckle: false,
                skip_blank_pages: false,
                ..CleanupOptions::default()
            };
            let color_result = clean_page_with_color(&gray, Some(&color), &color_options, 0)
                .expect("color cleanup of single-rule page should succeed");
            let output = &color_result.outputs[0];
            let dark_color_pixels = output
                .color_image
                .as_ref()
                .expect("color cleanup should emit an RGB raster")
                .data()
                .chunks_exact(3)
                .filter(|rgb| rgb[0] < 150 && rgb[1] < 150 && rgb[2] < 150)
                .count();
            assert!(
                dark_color_pixels >= 400,
                "single horizontal printed rule disappeared in Color output (crop={crop_content}): {dark_color_pixels} dark pixels"
            );
        }

        // Single shorter horizontal dark rule in Auto mode at 200 DPI with crop off.
        let mut sparse_auto = GrayImage::new(850, 1100, 255);
        fill(&mut sparse_auto, 300, 500, 550, 502, 20);
        assert!(!is_blank_scan_candidate(&sparse_auto, None));
        let auto_options = CleanupOptions {
            dpi: 200.0,
            source_dpi: Some(200.0),
            layout: LayoutMode::Single,
            output_mode: OutputMode::Auto,
            crop_content: false,
            match_page_size: false,
            normalize_illumination: false,
            despeckle: false,
            skip_blank_pages: false,
            ..CleanupOptions::default()
        };
        let auto_result = clean_page(&sparse_auto, &auto_options, 0)
            .expect("auto cleanup of sparse rule page should succeed");
        let dark_auto_pixels = match &auto_result.outputs[0].image {
            CleanupRaster::Bilevel(binary) => binary.count_black(),
            CleanupRaster::Gray(raster) => raster.data().iter().filter(|&&v| v < 200).count(),
        };
        assert!(
            dark_auto_pixels >= 200,
            "single horizontal printed rule disappeared in Auto output: {dark_auto_pixels} dark pixels"
        );

        // A 7 mm separator is the only ink on an A4 sheet at 200 dpi.
        let mut a4 = GrayImage::new(1654, 2339, 255);
        fill(&mut a4, 300, 900, 355, 902, 20);
        let result = clean_page(&a4, &auto_options, 0).unwrap();
        let ink = result.outputs[0]
            .image
            .to_gray()
            .data()
            .iter()
            .filter(|&&value| value < 200)
            .count();
        assert!(ink >= 40, "short separator disappeared: {ink} dark pixels");

        for (left, top, value) in [(4, 900, 20), (300, 5, 20), (300, 900, 220)] {
            let mut control = GrayImage::new(1654, 2339, 255);
            fill(&mut control, left, top, left + 55, top + 2, value);
            assert!(is_blank_scan_candidate(&control, None));
        }

        // Negative controls: top/bottom scanner edge bar and faint horizontal crease stay blank.
        let mut top_bar = GrayImage::new(600, 800, 255);
        fill(&mut top_bar, 80, 4, 520, 7, 10);
        assert!(
            is_blank_scan_candidate(&top_bar, None),
            "top scanner bar in the outer edge band must stay blank"
        );

        let mut faint_horizontal_crease = GrayImage::new(600, 800, 236);
        fill(&mut faint_horizontal_crease, 80, 360, 520, 364, 206);
        assert!(
            is_blank_scan_candidate(&faint_horizontal_crease, None),
            "faint horizontal fold crease must stay blank"
        );
    }
}
