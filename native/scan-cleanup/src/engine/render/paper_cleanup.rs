//! Grayscale cleanup whitens unmarked paper and isolated dust, keeping marks'
//! tone and halo. The picture owner is never touched, but a scanner strip under it is.

use super::*;
use crate::engine::edge_band::whiten_unkept;
use crate::engine::scanner_strip::scanner_strip;
use scan_primitives::morphology::reconstruct_binary;

/// Ink contrast against nearby paper, excluding slow paper gradients.
const MARK_CONTRAST: u8 = 24;
/// Minimum depth below page paper for stroke-scale faint pencil marks that
/// show clear contrast on both sides of the stroke.
const FAINT_MARK_CONTRAST: u8 = 14;
/// Opposed two-sided stroke contrast (sum of both sides) required for a faint
/// mark below `MARK_CONTRAST`, rejecting monotonic binding shadows and clouds.
const FAINT_OPPOSED_CONTRAST: u8 = 20;
/// Strong solid ink also survives without nearby paper.
const SOLID_MARK_CONTRAST: u8 = 64;
/// Dark pages have no light paper to clean.
const MIN_PAPER: u8 = 160;

/// Replaces owned acquisition taps with the paper beside them: each masked
/// run of a row is filled by interpolating the brightest of the few unmasked
/// samples on either side, so a binding rail on a shaded gutter leaves the
/// gutter's own tone rather than a white stripe. A run that spans its whole
/// row, as a head or tail acquisition zone does, has no paper beside it and
/// takes the paper above and below it in each column instead.
pub(crate) fn paint_owned_as_paper(
    gray: &mut GrayImage,
    mut color: Option<&mut RgbImage>,
    owned: &BinaryImage,
) {
    const SAMPLES: usize = 3;
    let (width, height) = (
        gray.width().min(owned.width()),
        gray.height().min(owned.height()),
    );
    let color_matches = color
        .as_deref()
        .is_some_and(|color| color.width() == gray.width() && color.height() == gray.height());
    let mut row_wide = Vec::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            if !owned.get(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && owned.get(x, y) {
                x += 1;
            }
            let end = x;
            let brightest = |range: std::ops::Range<usize>| {
                range
                    .filter(|&column| !owned.get(column, y))
                    .max_by_key(|&column| gray.get(column, y))
            };
            let left = brightest(start.saturating_sub(SAMPLES)..start);
            let right = brightest(end..(end + SAMPLES).min(width));
            let (left, right) = match (left, right) {
                (Some(left), Some(right)) => (left, right),
                (Some(only), None) | (None, Some(only)) => (only, only),
                (None, None) => {
                    row_wide.push(y);
                    continue;
                }
            };
            let span = (end - start + 1) as f64;
            let left_value = f64::from(gray.get(left, y));
            let right_value = f64::from(gray.get(right, y));
            for column in start..end {
                let fraction = (column - start + 1) as f64 / span;
                let value = left_value + (right_value - left_value) * fraction;
                gray.set(column, y, value.round().clamp(0.0, 255.0) as u8);
            }
            if color_matches {
                if let Some(color) = color.as_deref_mut() {
                    let left_rgb = color.get(left, y);
                    let right_rgb = color.get(right, y);
                    for column in start..end {
                        let fraction = (column - start + 1) as f64 / span;
                        let blend = |a: u8, b: u8| {
                            (f64::from(a) + (f64::from(b) - f64::from(a)) * fraction)
                                .round()
                                .clamp(0.0, 255.0) as u8
                        };
                        color.set(
                            column,
                            y,
                            [
                                blend(left_rgb[0], right_rgb[0]),
                                blend(left_rgb[1], right_rgb[1]),
                                blend(left_rgb[2], right_rgb[2]),
                            ],
                        );
                    }
                }
            }
        }
    }
    if row_wide.is_empty() {
        return;
    }
    let mut unpainted = BinaryImage::new(width, height);
    for &y in &row_wide {
        for x in 0..width {
            unpainted.set(x, y, owned.get(x, y));
        }
    }
    for x in 0..width {
        let mut y = 0;
        while y < height {
            if !unpainted.get(x, y) {
                y += 1;
                continue;
            }
            let start = y;
            while y < height && unpainted.get(x, y) {
                y += 1;
            }
            let end = y;
            let brightest = |rows: std::ops::Range<usize>| {
                rows.filter(|&row| !owned.get(x, row))
                    .max_by_key(|&row| gray.get(x, row))
            };
            let above = brightest(start.saturating_sub(SAMPLES)..start);
            let below = brightest(end..(end + SAMPLES).min(height));
            let (above, below) = match (above, below) {
                (Some(above), Some(below)) => (above, below),
                (Some(only), None) | (None, Some(only)) => (only, only),
                (None, None) => continue,
            };
            let span = (end - start + 1) as f64;
            for row in start..end {
                let fraction = (row - start + 1) as f64 / span;
                let value = f64::from(gray.get(x, above))
                    + (f64::from(gray.get(x, below)) - f64::from(gray.get(x, above))) * fraction;
                gray.set(x, row, value.round().clamp(0.0, 255.0) as u8);
                if color_matches {
                    if let Some(color) = color.as_deref_mut() {
                        let (a, b) = (color.get(x, above), color.get(x, below));
                        let blend = |a: u8, b: u8| {
                            (f64::from(a) + (f64::from(b) - f64::from(a)) * fraction)
                                .round()
                                .clamp(0.0, 255.0) as u8
                        };
                        color.set(
                            x,
                            row,
                            [blend(a[0], b[0]), blend(a[1], b[1]), blend(a[2], b[2])],
                        );
                    }
                }
            }
        }
    }
}

/// Retain printed dot ruling only with independently repeated spacing on both axes.
fn periodic_speck_labels(
    gray: &GrayImage,
    components: &ComponentMap,
    speck_area: usize,
    tolerance: usize,
) -> Vec<bool> {
    #[derive(Clone, Copy)]
    struct Dot {
        label: usize,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        area: usize,
        tone: u8,
    }
    fn comparable(a: &Dot, b: &Dot, tolerance: usize) -> bool {
        a.width.abs_diff(b.width) <= tolerance
            && a.height.abs_diff(b.height) <= tolerance
            && a.area.max(b.area) <= a.area.min(b.area).saturating_mul(4)
            && a.tone.abs_diff(b.tone) <= MARK_CONTRAST
    }
    fn axis_support(dots: &[Dot], tolerance: usize, vertical: bool) -> Vec<(u32, u32)> {
        // Two shifted bands tolerate small centre jitter at a band boundary.
        let mut support = Vec::new();
        let band = 4 * tolerance + 1;
        let coords = |dot: &Dot| {
            if vertical {
                (dot.y, dot.x)
            } else {
                (dot.x, dot.y)
            }
        };
        let mut ordered = dots.to_vec();
        for shift in [0, 2 * tolerance + 1] {
            ordered.sort_unstable_by_key(|dot| {
                let (along, cross) = coords(dot);
                ((cross + shift) / band, along, dot.label)
            });
            // A single dust speck between printed dots must not split the row.
            // Try triples with at most one skipped candidate.
            for i in 0..ordered.len().saturating_sub(2) {
                for (j, k) in [(i + 1, i + 2), (i + 1, i + 3), (i + 2, i + 3)] {
                    let Some(c) = ordered.get(k) else {
                        continue;
                    };
                    let (a, b) = (&ordered[i], &ordered[j]);
                    let (ax, ay) = coords(a);
                    let (bx, by) = coords(b);
                    let (cx, cy) = coords(c);
                    if (ay + shift) / band != (by + shift) / band
                        || (ay + shift) / band != (cy + shift) / band
                        || ay.max(by).max(cy) - ay.min(by).min(cy) > 2 * tolerance
                        || !comparable(a, b, tolerance)
                        || !comparable(b, c, tolerance)
                        || !comparable(a, c, tolerance)
                    {
                        continue;
                    }
                    let d1 = bx.saturating_sub(ax);
                    let d2 = cx.saturating_sub(bx);
                    if d1 <= 2 * tolerance || d2 <= 2 * tolerance || d1.abs_diff(d2) > 4 * tolerance
                    {
                        continue;
                    }
                    let pitch = (d1 + d2) / 2;
                    // ComponentMap dimensions and labels are u32.
                    support.extend([a, b, c].map(|dot| (dot.label as u32, pitch as u32)));
                }
            }
        }
        support.sort_unstable();
        support.dedup();
        support
    }
    let slots = components.components().len() + 1;
    let tolerance = tolerance.max(1);
    let mut dots: Vec<_> = components
        .components()
        .iter()
        .filter_map(|component| {
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            if component.area > speck_area
                || width > 2 * height
                || height > 2 * width
                || 2 * component.area < width * height
            {
                return None;
            }
            let x = (component.left + component.right) / 2;
            let y = (component.top + component.bottom) / 2;
            Some(Dot {
                label: component.label as usize,
                x,
                y,
                width,
                height,
                area: component.area,
                tone: gray.get(x, y),
            })
        })
        .collect();
    if dots.len() < 9 {
        return Vec::new();
    }
    let intersect = |dots: &[Dot]| {
        let h = axis_support(dots, tolerance, false);
        let v = axis_support(dots, tolerance, true);
        let mut joined = vec![false; slots];
        let mut at = 0;
        let pitch_tolerance = (2 * tolerance) as u32;
        for (label, pitch) in h {
            while let Some(&(other, p)) = v.get(at) {
                if other < label || (other == label && p.saturating_add(pitch_tolerance) < pitch) {
                    at += 1;
                } else {
                    break;
                }
            }
            if v.get(at)
                .is_some_and(|&(other, p)| other == label && p.abs_diff(pitch) <= pitch_tolerance)
            {
                joined[label as usize] = true;
            }
        }
        joined
    };
    let joined = intersect(&dots);
    dots.retain(|dot| joined[dot.label]);
    if dots.len() < 9 {
        return Vec::new();
    }
    // Refine the census so a lone cross cannot corroborate its centre.
    let joined = intersect(&dots);
    if joined.iter().filter(|&&keep| keep).count() < 9 {
        return Vec::new();
    }
    joined
}

#[cfg(test)]
pub(crate) fn whiten_unmarked_paper(
    gray: &mut GrayImage,
    picture: Option<&BinaryImage>,
    calibration: PageCalibration,
    dpi: f64,
) {
    whiten_unmarked_paper_protected(gray, picture, None, [None, None], None, calibration, dpi);
}

pub(crate) fn whiten_unmarked_paper_protected(
    gray: &mut GrayImage,
    picture: Option<&BinaryImage>,
    faint_writing: Option<&BinaryImage>,
    [manual_picture, manual_protected]: [Option<&BinaryImage>; 2],
    acquisition_edge: Option<&BinaryImage>,
    calibration: PageCalibration,
    dpi: f64,
) {
    let (width, height) = (gray.width(), gray.height());
    if width == 0 || height == 0 {
        return;
    }
    let scale = dpi.max(1.0) / calibration.effective_dpi.max(1.0);
    let (stroke, x_height) = if calibration.valid {
        (
            calibration.stroke_width_px * scale,
            calibration.x_height_px * scale,
        )
    } else {
        (dpi / 150.0, dpi / 18.0)
    };
    let page_paper = paper_reference(gray);
    if page_paper < MIN_PAPER {
        return;
    }
    let paper_radius = (stroke.round() as usize).max(4);
    let paper = erode_gray(gray, paper_radius, paper_radius);
    let marks = BinaryImage::from_fn_parallel(width, height, |x, y| {
        let value = gray.get(x, y);
        let depth = page_paper.saturating_sub(value);
        // Both sides of a soft core contribute stroke-scale contrast;
        // a one-sided paper gradient cannot seed it.
        let opposed_contrast = |dx, dy| {
            gray.get(x.saturating_sub(dx), y.saturating_sub(dy))
                .min(gray.get((x + dx).min(width - 1), (y + dy).min(height - 1)))
                .saturating_sub(value)
                .saturating_mul(2)
        };
        let opposed = opposed_contrast(paper_radius, 0).max(opposed_contrast(0, paper_radius));
        paper.get(x, y).saturating_sub(value) >= MARK_CONTRAST
            || depth >= SOLID_MARK_CONTRAST
            || (depth >= FAINT_MARK_CONTRAST && opposed >= FAINT_OPPOSED_CONTRAST)
    });
    drop(paper);
    let speck_area = (stroke * stroke).round().max(4.0) as usize;
    let reach = ((2.0 * x_height).round() as usize).max(4);
    let components = ComponentMap::from_binary(&marks);
    let specks = components.retain(|component| component.area <= speck_area);
    // A speck stays near a larger mark or in a group whose combined ink is
    // larger than a speck. Specks within reach meet after growing by half of it.
    let near_large = dilate(&marks.subtract(&specks), reach, reach);
    let groups = ComponentMap::from_binary(&dilate(&specks, reach.div_ceil(2), reach.div_ceil(2)));
    let comp_slots = components.components().len() + 1;
    let mut group_of = vec![0usize; comp_slots];
    let mut touches_near_large = vec![false; comp_slots];
    components.for_each_run(|y, x0, x1, label_u32| {
        let label = label_u32 as usize;
        if components.components()[label - 1].area > speck_area {
            return;
        }
        if group_of[label] == 0 {
            group_of[label] = groups.label_at(x0, y) as usize;
        }
        if !touches_near_large[label] && (x0..x1).any(|x| near_large.get(x, y)) {
            touches_near_large[label] = true;
        }
    });
    // Two aligned dots can be a colon even when their combined area
    // fits under the dust threshold. Require matching compact marks.
    #[derive(Clone, Default)]
    struct SpeckGroup<'a> {
        area: usize,
        first: Option<&'a scan_primitives::Component>,
        colon: bool,
    }
    let mut speck_groups = vec![SpeckGroup::default(); groups.components().len() + 1];
    for c in components
        .components()
        .iter()
        .filter(|c| c.area <= speck_area)
    {
        let group = &mut speck_groups[group_of[c.label as usize]];
        if let Some(a) = group.first {
            let size = a.bottom + 1 - a.top;
            group.colon = group.area == a.area
                && size >= 2
                && (a.right + 1 - a.left).abs_diff(size) <= 1
                && (c.bottom + 1 - c.top).abs_diff(size) <= 1
                && a.left.abs_diff(c.left) <= 1
                && a.right.abs_diff(c.right) <= 1
                && a.area.min(c.area) * 2 >= a.area.max(c.area)
                && (2 * size..=6 * size).contains(&a.top.abs_diff(c.top));
        } else {
            group.first = Some(c);
        }
        group.area += c.area;
    }
    // A thin digit can have less ink than a dust spot. Require a dark
    // upright stem and a projecting stroke to exclude isolated hairs.
    let minimum_stroke = (dpi / 25.4).round() as usize;
    let keep_ordinary = |component: &scan_primitives::Component| {
        let label = component.label as usize;
        component.area > speck_area
            || speck_groups[group_of[label]].area > speck_area
            || speck_groups[group_of[label]].colon
            || (component.bottom + 1 - component.top >= minimum_stroke
                && component.right > component.left
                && !crate::content::filled_spot(component)
                && (component.left..=component.right).any(|x| {
                    (component.top..=component.bottom)
                        .filter(|&y| {
                            components.label_at(x, y) == component.label
                                && gray.get(x, y) <= page_paper / 3
                        })
                        .count()
                        >= minimum_stroke
                }))
            || touches_near_large[label]
    };
    let ruled_dots = if components
        .components()
        .iter()
        .any(|component| !keep_ordinary(component))
    {
        periodic_speck_labels(
            gray,
            &components,
            speck_area,
            scale.round().max(1.) as usize,
        )
    } else {
        Vec::new()
    };
    let kept = components.retain(|component| {
        keep_ordinary(component)
            || ruled_dots
                .get(component.label as usize)
                .copied()
                .unwrap_or(false)
    });
    // Follow admitted ink through its core, including filled interiors.
    let cores = BinaryImage::from_fn_parallel(width, height, |x, y| {
        kept.get(x, y) || page_paper.saturating_sub(gray.get(x, y)) >= MARK_CONTRAST
    });
    let mut strip = scanner_strip(&marks, gray, stroke);
    if let Some(acquisition_edge) = acquisition_edge {
        strip = strip.or(acquisition_edge);
    }
    // A picture component that extends into the page interior beyond the edge
    // strip is a bleed-to-edge plate, not an edge-confined scanner shadow.
    if let Some(picture_mask) = picture {
        if strip.count_black() > 0 {
            let interior_picture = reconstruct_binary(&picture_mask.subtract(&strip), picture_mask);
            strip = strip.subtract(&interior_picture);
        }
    }
    if let Some(faint_writing) = faint_writing {
        strip = strip.subtract(faint_writing);
    }
    if let Some(manual_protected) = manual_protected {
        strip = strip.subtract(manual_protected);
    }
    let kept = reconstruct_binary(&kept, &cores).subtract(&strip);
    let halo = ((x_height / 2.0).round() as usize).max(2);
    let mut keep = dilate(&kept, halo, halo);
    if let Some(faint_writing) = faint_writing {
        keep = keep.or(&dilate(faint_writing, halo, halo));
    }
    if let Some(manual_protected) = manual_protected {
        // A hand crop protects even a solitary mark, while the plain
        // paper between marks is still cleaned. Picture zones keep all tones.
        keep = keep.or(&manual_protected.and(&marks));
    }
    if let Some(manual_picture) = manual_picture {
        keep = keep.or(manual_picture);
    }
    whiten_unkept(gray, &keep, picture, &strip);
}

#[cfg(test)]
#[path = "paper_cleanup_tests.rs"]
mod tests;
