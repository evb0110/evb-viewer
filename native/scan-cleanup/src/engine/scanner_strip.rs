//! Only supported tracks within an edge candidate belong to the scanner.
use crate::edge_artifacts::side_edge_rails;
use scan_primitives::{BinaryImage, Component, ComponentMap, GrayImage};

/// Test each parallel track separately. An attached stem does not share
/// the rail's span. A broken rail can repeat at a regular pitch, but a dark
/// letter interrupting a pale track cannot borrow the pale samples' support.
pub(super) fn mark_tracks(
    removed: &mut BinaryImage,
    gray: &GrayImage,
    c: &Component,
    pixels: impl Iterator<Item = (usize, usize)> + Clone,
    vertical: bool,
    thickness: std::ops::RangeInclusive<usize>,
    allow_dark: bool,
) {
    let width = c.right + 1 - c.left;
    let height = c.bottom + 1 - c.top;
    let (length, depth) = if vertical {
        (height, width)
    } else {
        (width, height)
    };
    let coordinates = |x: usize, y: usize| {
        if vertical {
            (y - c.top, x - c.left)
        } else {
            (x - c.left, y - c.top)
        }
    };
    let (first, last) = if vertical {
        (c.left, gray.width() - 1 - c.right)
    } else {
        (c.top, gray.height() - 1 - c.bottom)
    };
    // Keep the outermost contiguous run. Never fill pinholes.
    let mut rows = vec![(0usize, 0usize); length];
    let mut broken = vec![false; length];
    let mut tracks = vec![[(0usize, 0usize); 2]; depth];
    for (x, y) in pixels.clone() {
        let (along, across) = coordinates(x, y);
        let tone = usize::from(gray.get(x, y) <= 96);
        let (start, width) = &mut rows[along];
        broken[along] |= *width > 0 && *start + *width + 1 == across;
        if *width > 0 && *start + *width == across {
            *width += 1;
        } else if *width == 0 || last < first {
            (*start, *width) = (across, 1);
        }
        let (last, pitch) = &mut tracks[across][tone];
        let step = along + 1 - *last;
        if *last == 0 {
            if step > 3 {
                *pitch = usize::MAX;
            }
        } else if *pitch == 0 && *last <= step {
            *pitch = step;
        } else if *pitch != step {
            *pitch = usize::MAX;
        }
        *last = along + 1;
    }
    // Cap joins at the narrow end of the measured width range.
    let intact = (0..length).filter(|&j| !broken[j]);
    let mut widths: Vec<_> = intact.map(|j| rows[j].1).collect();
    widths.sort_unstable();
    let quantile = |i: usize| widths.get(i).copied().unwrap_or(0);
    let rail = quantile(widths.len() / 2);
    let noise = (quantile(widths.len() * 9 / 10) - rail)
        .min(3)
        .min(rail / 3);
    let from_start = first <= last;
    let outer = |(start, n): (usize, usize)| if from_start { start } else { start + n };
    let mut proven_rows = Vec::new();
    let mut limits = vec![0..0; length];
    let mut tones = Vec::new();
    for (j, row @ (start, n)) in rows.iter().copied().enumerate() {
        let follows =
            |&r: &(usize, usize)| r.1 + noise >= rail && outer(row).abs_diff(outer(r)) <= 1;
        let adjacent = |k: usize| rows.get(k).is_some_and(follows);
        let aligned = (1..=2).any(|d| adjacent(j.wrapping_sub(d)) || adjacent(j + d));
        if rail == 0 || n + noise < rail || !aligned {
            continue;
        }
        let width = if n > rail + noise { rail - noise } else { n };
        let left = if from_start { start } else { start + n - width };
        let inward = if from_start {
            left + width
        } else {
            depth - left
        };
        if inward > *thickness.end() {
            continue;
        }
        let mid = left + width / 2;
        let (x, y) = if vertical { (mid, j) } else { (j, mid) };
        tones.push(gray.get(c.left + x, c.top + y));
        limits[j] = left..left + width;
        proven_rows.push(j);
    }
    if thickness.contains(&rail) && length >= rail * 8 && tones.len() * 4 >= length * 3 {
        tones.sort_unstable();
        let middle = tones[tones.len() / 2];
        // Only measured grain can justify darker samples in a pale rail.
        let spread = middle - tones[tones.len() / 4];
        let floor = middle.saturating_sub(spread.saturating_mul(3).min(48));
        // Only original, proven neighbours can lend their intersection.
        for pair in proven_rows.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b > a + 1 && outer(rows[a]).abs_diff(outer(rows[b])) <= 1 {
                let shared = limits[a].start.max(limits[b].start)..limits[a].end.min(limits[b].end);
                for j in (a + 1).max(b.saturating_sub(2))..b.min(a + 3) {
                    if broken[j] {
                        limits[j] = shared.clone();
                    }
                }
            }
        }
        for (x, y) in pixels {
            let (j, i) = coordinates(x, y);
            let value = gray.get(x, y);
            if limits[j].contains(&i) && value >= floor && (allow_dark || value > 96) {
                removed.set(x, y, true);
            }
        }
        return;
    }
    // Only adjacent tracks of the required thickness form a strip. A
    // single printed rule touching a digit cannot use the digit's width.
    let supported = |i: usize, tone: usize| {
        let (last, pitch) = tracks[i][tone];
        (1..=3).contains(&pitch) && last + pitch > length && (tone == 0 || allow_dark)
    };
    // Only the outside run is a scanner candidate. A parallel printed
    // rule joined by a bridge has equally long tracks on the inside.
    let mut accepted = vec![false; depth];
    let mut start = 0;
    for i in 0..=depth {
        if i == depth || !(supported(i, 0) || supported(i, 1)) {
            if ((first <= last && start == 0) || (last <= first && i == depth))
                && thickness.contains(&(i - start))
            {
                accepted[start..i].fill(true);
            }
            start = i + 1;
        }
    }
    for (x, y) in pixels {
        let (_, i) = coordinates(x, y);
        if accepted[i] && supported(i, usize::from(gray.get(x, y) <= 96)) {
            removed.set(x, y, true);
        }
    }
}

/// A side strip runs nearly the full height and is wider than two strokes.
pub(crate) fn scanner_strip(marks: &BinaryImage, gray: &GrayImage, stroke: f64) -> BinaryImage {
    let mut strip = BinaryImage::new(marks.width(), marks.height());
    let rails = ComponentMap::from_binary(&side_edge_rails(marks, None).0);
    for c in rails.components() {
        if (c.bottom + 1 - c.top) * 10 >= marks.height() * 9 {
            mark_tracks(
                &mut strip,
                gray,
                c,
                rails.pixels_for(c.label),
                true,
                ((2. * stroke) as usize + 1)..=marks.width(),
                true,
            );
        }
    }
    strip
}
