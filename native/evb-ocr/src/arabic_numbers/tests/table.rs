use super::*;
use std::time::{Duration, Instant};

// A ten-point ٢ at 150 dpi, repeated on either side of a cell boundary.
const TWO: [&str; 16] = [
    "##.....##",
    "#########",
    "########.",
    "##.......",
    "##.......",
    "##.......",
    ".##......",
    ".##......",
    ".##......",
    "..##.....",
    "..##.....",
    "..##.....",
    "..##.....",
    "..##.....",
    "..##.....",
    "..#......",
];

fn stamp(page: &mut [u8], width: usize, scale: usize, left: usize, top: usize, rows: &[&str]) {
    for (dy, row) in rows.iter().enumerate() {
        for (dx, pixel) in row.bytes().enumerate() {
            if pixel == b'#' {
                let x = left + dx * scale;
                for y in top + dy * scale..top + (dy + 1) * scale {
                    page[y * width + x..][..scale].fill(0);
                }
            }
        }
    }
}

#[test]
fn separate_digits_survive_table_rules() {
    let mut failures = Vec::new();
    for scale in [1, 2, 4] {
        for kind in ["solid", "dotted", "broken", "double"] {
            let mut total = Duration::ZERO;
            let mut right = 0;
            let mut rules = 0;
            let mut joined = 0;
            for degrees in [0., 1., -2., 3.] {
                for pen in [scale, 2 * scale] {
                    for gap in [0, 2 * scale] {
                        let (time, hits, extra, merged) =
                            check_cells(scale, kind, degrees, pen, gap);
                        total += time;
                        right += hits;
                        rules += extra;
                        joined += usize::from(merged);
                        if hits != 2 || extra != 0 || merged {
                            failures.push((
                                scale * 150,
                                kind,
                                degrees,
                                pen,
                                gap,
                                hits,
                                extra,
                                merged,
                            ));
                        }
                    }
                }
            }
            eprintln!(
                "{} dpi {kind}: {right}/32, rules={rules}, joined={joined}, mean per page {:?}",
                150 * scale,
                total / 16
            );
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

fn check_cells(
    scale: usize,
    kind: &str,
    degrees: f64,
    pen: usize,
    gap: usize,
) -> (Duration, usize, usize, bool) {
    let network = ArabicDigits::shared().unwrap();
    let stop = Stop::default();
    let (w, h) = (80 * scale, 112 * scale);
    let top = 48 * scale;
    let letters = (20 * scale) as f64;
    let mut page = vec![255; w * h];
    let double = kind == "double";
    let x = w / 2;
    for y in 0..h {
        let shift = (y as f64 - top as f64) * degrees.to_radians().tan();
        let start = y * w + (x as f64 + shift).round() as usize;
        // Start a dot or dash at the top of the ٢ so gap
        // zero always joins the ink of the two cells.
        let phase = |period| (y + period - top % period) % period;
        let dark = match kind {
            "dotted" => phase(4 * pen) < pen,
            "broken" => phase(21 * scale) < 14 * scale,
            _ => true,
        };
        if dark {
            page[start..][..pen].fill(0);
            if double {
                page[start + pen + scale..][..pen].fill(0);
            }
        }
    }
    let left = x - gap - TWO[0].len() * scale;
    let other = x + pen + if double { pen + scale } else { 0 } + gap;
    for start in [left, other] {
        stamp(&mut page, w, scale, start, top, &TWO);
    }
    let now = Instant::now();
    let ink = shapes::Ink::new(network, &page, [w, h], 3., 3. * letters, stop).unwrap();
    let found = numbers::find(&ink, letters, &[], stop).unwrap();
    let elapsed = now.elapsed();
    let digits: Vec<_> = found.iter().flat_map(|n| &n.digits).collect();
    let inside = |digit: &Digit, start: usize| {
        let center = (digit.bbox[0] + digit.bbox[2]) / 2.;
        (start as f64..(start + TWO[0].len() * scale) as f64).contains(&center)
            && digit.bbox[1] >= top as f64
            && digit.bbox[3] <= (top + TWO.len() * scale) as f64
    };
    let hits = [left, other]
        .into_iter()
        .filter(|&start| digits.iter().any(|d| d.value == 2 && inside(d, start)))
        .count();
    let extra = digits.len() - hits;
    let merged = found.iter().any(|n| n.digits.len() > 1);
    // The first reader missed the second cell. Even in one block, the
    // first word cannot grow into it.
    let row = line(1, top as i32, &[("٢", left as i32)]);
    let result = after(vec![row], found);
    (
        elapsed,
        hits,
        extra,
        merged || !matches!(result.as_str(), "٢" | "٢ ٢"),
    )
}

/// Small print in a block under the same OCR settings as larger body text.
/// The first reader's eight other words set the median height to 36 px.
fn small_entry(dashed: bool, left_read: bool) -> Vec<(String, [i32; 4])> {
    let (width, height) = (360, 170);
    let mut page = vec![255; width * height];
    for x in [29, 43] {
        stamp(&mut page, width, 1, x, 48, &TWO);
    }
    for y in 0..112 {
        if (48..62).contains(&y) || dashed && (y + 15) % 21 < 14 {
            page[y * width + 40] = 0;
        }
    }
    let mut lines = Vec::new();
    if left_read {
        lines.push(line(1, 48, &[("٢", 29)]));
    }
    let words: Vec<_> = (0..8).map(|n| ("باب", 310 - 40 * n)).collect();
    let mut body = line(2, 120, &words);
    for word in &mut body.words {
        word.bbox.bottom = 156;
    }
    lines.push(body);
    let reads = readings(&lines);
    correct(
        &mut lines,
        reads,
        ImageRef::Gray {
            width,
            height,
            data: &page,
        },
        Stop::default(),
    )
    .unwrap();
    lines
        .into_iter()
        .flat_map(|l| l.words)
        .filter(|w| w.bbox.top < 112)
        .map(|w| {
            let b = w.bbox;
            (w.text, [b.left, b.top, b.right, b.bottom])
        })
        .collect()
}

#[test]
fn short_dashes_neither_extend_a_word_nor_insert_a_number_across_cells() {
    assert_eq!(small_entry(true, true), [("٢".into(), [29, 48, 39, 78])]);
    assert!(small_entry(true, false).is_empty());
}

#[test]
fn a_single_one_between_twos_can_still_complete_the_word() {
    assert_eq!(small_entry(false, true), [("٢١٢".into(), [29, 48, 52, 78])]);
}

#[test]
fn aligned_stems_keep_their_ink_without_supplying_new_digits() {
    let mut page = vec![255; 80 * 96];
    for top in [0, 24, 48, 72] {
        for y in top..top + 16 {
            page[y * 80 + 40..][..2].fill(0);
        }
    }
    let stop = Stop::default();
    let ink = shapes::Ink::new(
        ArabicDigits::shared().unwrap(),
        &page,
        [80, 96],
        3.,
        60.,
        stop,
    )
    .unwrap();
    let boxes: Vec<_> = ink.shapes.iter().map(|s| s.bbox).collect();
    assert_eq!(boxes, [0, 24, 48, 72].map(|y| [40, y, 42, y + 16]));
    assert!(numbers::find(&ink, 20., &[], stop).unwrap().is_empty());
}

#[test]
fn plain_text_columns_keep_their_letters() {
    let arabic = [
        "............#..",
        "............#..",
        "............#..",
        "............#..",
        "............#..",
        "............#..",
        "#......#....#.#",
        "########....###",
        "...............",
        "...##........#.",
    ];
    let latin = [
        "####.####.####.####",
        ".##..#....#.....##.",
        ".##..#....#.....##.",
        ".##..###..####..##.",
        ".##..#.......#..##.",
        ".##..#.......#..##.",
        ".##..####.####..##.",
    ];
    for (word, rows) in [("باب", &arabic[..]), ("TEST", &latin[..])] {
        for scale in [1, 2, 4] {
            let (width, height) = (150 * scale, 128 * scale);
            let mut page = vec![255; width * height];
            let mut lines = Vec::new();
            for top in [8, 38, 68, 98] {
                let mut row = line(1, top, &[(word, 85), (word, 15)]);
                for w in &mut row.words {
                    let left = w.bbox.left as usize * scale;
                    stamp(
                        &mut page,
                        width,
                        scale * 2,
                        left,
                        top as usize * scale,
                        rows,
                    );
                    w.bbox.left = left as i32;
                    w.bbox.right = (left + rows[0].len() * 2 * scale) as i32;
                    w.bbox.top = top * scale as i32;
                    w.bbox.bottom = w.bbox.top + (20 * scale) as i32;
                }
                lines.push(row);
            }
            let expected = text(&lines);
            let reads = readings(&lines);
            correct(
                &mut lines,
                reads,
                ImageRef::Gray {
                    width,
                    height,
                    data: &page,
                },
                Stop::default(),
            )
            .unwrap();
            assert_eq!(text(&lines), expected);
        }
    }
}
