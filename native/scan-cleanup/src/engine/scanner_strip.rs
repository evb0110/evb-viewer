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
    runs: &[(u32, u32, u32)],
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
    // A continuous strip or a regular broken one must persist from
    // end to end. Reject irregular gaps instead of filling them in.
    let mut tracks = vec![[(0usize, 0usize); 2]; depth];
    for &(y, l, r) in runs {
        let y = y as usize;
        for x in l as usize..r as usize {
            let (along, across) = coordinates(x, y);
            let tone = usize::from(gray.get(x, y) <= 96);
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
    }
    // Only adjacent tracks of the required thickness form a strip. A
    // single printed rule touching a digit cannot use the digit's width.
    let supported = |i: usize, tone: usize| {
        let (last, pitch) = tracks[i][tone];
        (1..=3).contains(&pitch) && last + pitch > length && (tone == 0 || allow_dark)
    };
    // Only the outside run is a scanner candidate. A parallel printed
    // rule joined by a bridge has equally long tracks on the inside.
    let (first, last) = if vertical {
        (c.left, gray.width() - 1 - c.right)
    } else {
        (c.top, gray.height() - 1 - c.bottom)
    };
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
    for &(y, l, r) in runs {
        let y = y as usize;
        for x in l as usize..r as usize {
            let (_, i) = coordinates(x, y);
            if accepted[i] && supported(i, usize::from(gray.get(x, y) <= 96)) {
                removed.set(x, y, true);
            }
        }
    }
}

/// A side strip runs nearly the full height and is wider than two strokes.
pub(crate) fn scanner_strip(marks: &BinaryImage, gray: &GrayImage, stroke: f64) -> BinaryImage {
    let mut strip = BinaryImage::new(marks.width(), marks.height());
    let rails = ComponentMap::from_binary(&side_edge_rails(marks, None).0);
    let runs = rails.runs_by_component();
    for c in rails.components() {
        if (c.bottom + 1 - c.top) * 10 >= marks.height() * 9 {
            mark_tracks(
                &mut strip,
                gray,
                c,
                runs.runs_for(c.label),
                true,
                ((2. * stroke) as usize + 1)..=marks.width(),
                true,
            );
        }
    }
    strip
}
