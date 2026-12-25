//! Dark-side edge structure that keeps a blank-looking leaf from being erased:
//! standalone glyphs, short aligned text, and not a column of crease fragments.

use crate::edge_artifacts::side_edge_rails;
use crate::mode_select::{BLANK_EDGE_BAND_FRACTION, BLANK_EDGE_DIFFERENCE};
use scan_primitives::{BinaryImage, Component, ComponentMap, GrayImage};

/// Step that marks a faint stroke at half the analysis scale. Print of the
/// reverse page up to about 18 levels deep stays below it.
const FAINT_LINE_EDGE_DIFFERENCE: u8 = 8;
const FAINT_LINE_MIN_MARK_AREA: usize = 8;
const FAINT_LINE_MIN_MARKS: usize = 5;

/// Pixels on the dark side of a step of at least `difference` levels between
/// neighbours.
fn dark_side_edges(image: &GrayImage, difference: u8) -> BinaryImage {
    let mut edges = BinaryImage::new(image.width(), image.height());
    for y in 0..image.height() {
        for x in 0..image.width() {
            let value = image.get(x, y);
            let neighbors = [(x > 0).then(|| (x - 1, y)), (y > 0).then(|| (x, y - 1))];
            for (neighbor_x, neighbor_y) in neighbors.into_iter().flatten() {
                let neighbor = image.get(neighbor_x, neighbor_y);
                if value.abs_diff(neighbor) >= difference {
                    if value <= neighbor {
                        edges.set(x, y, true);
                    } else {
                        edges.set(neighbor_x, neighbor_y, true);
                    }
                }
            }
        }
    }
    edges
}

/// Soft pencil has no step of `BLANK_EDGE_DIFFERENCE` between neighbouring
/// pixels, so its strokes are invisible to `has_coherent_edge_structure`. At
/// half the analysis scale the same slope is twice as steep. Only a row of
/// similar marks beside each other counts: a crease is one tall line or a
/// column of fragments, dust stands alone, and the scattered light of the
/// reverse page's print rises more slowly than a stroke on this side.
pub(crate) fn has_faint_written_line(
    image: &GrayImage,
    (left, top, right, bottom): (usize, usize, usize, usize),
) -> bool {
    let mut half = GrayImage::new((right - left) / 2, (bottom - top) / 2, 255);
    for y in 0..half.height() {
        let upper = &image.row(top + 2 * y)[left..right];
        let lower = &image.row(top + 2 * y + 1)[left..right];
        for ((target, a), b) in half
            .row_mut(y)
            .iter_mut()
            .zip(upper.as_chunks::<2>().0)
            .zip(lower.as_chunks::<2>().0)
        {
            let sum = a
                .iter()
                .chain(b)
                .map(|&value| u16::from(value))
                .sum::<u16>();
            *target = ((sum + 2) / 4) as u8;
        }
    }
    let maximum_height = half.height() / 20;
    let edges = dark_side_edges(&half, FAINT_LINE_EDGE_DIFFERENCE);
    let components = ComponentMap::from_binary(&edges);
    let mut marks = components
        .components()
        .iter()
        .filter(|mark| {
            let height = mark.bottom - mark.top + 1;
            mark.right > mark.left
                && (3..=maximum_height).contains(&height)
                && mark.area >= FAINT_LINE_MIN_MARK_AREA
        })
        .collect::<Vec<_>>();
    marks.sort_unstable_by_key(|mark| mark.left);
    (0..marks.len()).any(|start| {
        let mut last = marks[start];
        let mut length = 1;
        for &next in &marks[start + 1..] {
            let last_height = last.bottom - last.top + 1;
            if next.left > last.right + 1 + maximum_height * 4 {
                break;
            }
            let next_height = next.bottom - next.top + 1;
            let tallest = last_height.max(next_height);
            if next.left > last.right
                && next.left - last.right - 1 <= tallest * 4
                && tallest <= last_height.min(next_height) * 2
                && (next.top + next.bottom).abs_diff(last.top + last.bottom) <= tallest
            {
                last = next;
                length += 1;
                if length == FAINT_LINE_MIN_MARKS {
                    return true;
                }
            }
        }
        false
    })
}

/// Global coverage is intentionally not sufficient to erase a page: a short
/// word or page number can occupy less than the blank-coverage hysteresis. This
/// retains compact, connected dark-side edge structures while ignoring
/// isolated sensor noise. It is relative to neighbouring pixels, so changing
/// the paper from light gray to dark gray does not change the verdict.
pub(crate) fn has_coherent_edge_structure(image: &GrayImage) -> bool {
    let edges = dark_side_edges(image, BLANK_EDGE_DIFFERENCE);

    let minimum_height = ((image.height() as f64 * 0.003).round() as usize).clamp(2, 6);
    let minimum_area = minimum_height.saturating_mul(3);
    let maximum_width = (image.width() / 5).max(1);
    let maximum_height = (image.height() / 5).max(1);
    let (rails, _) = side_edge_rails(&edges, None);
    let components = ComponentMap::from_binary(&edges.subtract(&rails));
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
            && width >= min_horizontal_rule
            && width >= height.saturating_mul(4)
            && component.area >= width;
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
        height >= minimum_height.saturating_mul(3)
            && component.area >= minimum_area.saturating_mul(2)
            && width.saturating_mul(8) >= height
            && height.saturating_mul(8) >= width
            && !is_crease_fragment(component)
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

#[cfg(test)]
mod tests {
    use crate::mode_select::is_blank_scan_candidate;
    use scan_primitives::GrayImage;

    /// Slanted strokes whose sides fall by `step` levels a pixel to `depth`
    /// below the paper, over a paper grain of one level.
    fn pencil_page(depth: i32, step: i32) -> GrayImage {
        let mut gray = GrayImage::new(1_240, 1_754, 225);
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                gray.set(x, y, 224 + ((x * 7 + y * 13) % 3) as u8);
            }
        }
        for line in 0..2 {
            for stroke in 0..20 {
                for y in 0..18usize {
                    let middle = 250 + stroke * 18 + (18 - y) / 3;
                    for x in middle - 5..=middle + 5 {
                        let darker = depth - step * x.abs_diff(middle) as i32;
                        if darker > 0 {
                            gray.set(x, 460 + line * 55 + y, (225 - darker) as u8);
                        }
                    }
                }
            }
        }
        gray
    }

    #[test]
    fn a_page_with_only_soft_pencil_lines_is_not_a_blank_candidate() {
        let page = pencil_page(24, 10);
        assert!(!super::has_coherent_edge_structure(&page));
        assert!(
            !is_blank_scan_candidate(&page, None),
            "two soft pencil lines were taken for an empty page",
        );
    }

    #[test]
    fn scattered_print_of_the_reverse_page_stays_a_blank_candidate() {
        for depth in [0, 8, 14] {
            assert!(
                is_blank_scan_candidate(&pencil_page(depth, 3), None),
                "depth {depth}",
            );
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
