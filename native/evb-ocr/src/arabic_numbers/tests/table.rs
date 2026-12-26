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

/// The eight other words set the body height independently of the digits.
fn small_entry(
    middle: impl Fn(usize) -> bool,
    left_read: bool,
    pen: usize,
    body_height: i32,
    scale: usize,
) -> Vec<(String, [i32; 4])> {
    let (width, height) = (360 * scale, 170 * scale);
    let mut page = vec![255; width * height];
    for x in [29, 42 + pen] {
        stamp(&mut page, width, scale, x * scale, 48 * scale, &TWO);
    }
    for y in 0..112 * scale {
        if middle(y / scale) {
            page[y * width + 40 * scale..][..pen * scale].fill(0);
        }
    }
    let mut lines = Vec::new();
    if left_read {
        lines.push(line(1, 48, &[("٢", 29)]));
    }
    let words: Vec<_> = (0..8).map(|n| ("باب", 310 - 40 * n)).collect();
    let mut body = line(2, 120, &words);
    for word in &mut body.words {
        word.bbox.bottom = 120 + body_height;
    }
    lines.push(body);
    let mut reads = readings(&lines);
    let resize = |b: &mut BBox| {
        *b = edit::on_page(
            &[b.left, b.top, b.right, b.bottom].map(f64::from),
            scale as f64,
        );
    };
    for line in &mut lines {
        resize(&mut line.bbox);
        resize(&mut line.block_bbox);
        resize(&mut line.paragraph_bbox);
        for word in &mut line.words {
            resize(&mut word.bbox);
        }
    }
    for sign in reads.iter_mut().flat_map(|r| &mut r.signs) {
        resize(&mut sign.bbox);
    }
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
        .filter(|w| w.bbox.top < 112 * scale as i32)
        .map(|w| {
            let b = w.bbox;
            (w.text, [b.left, b.top, b.right, b.bottom])
        })
        .collect()
}

#[test]
fn short_dashes_neither_extend_a_word_nor_insert_a_number_across_cells() {
    for (pen, body, scale) in [
        (1, 36, 1),
        (2, 10, 1),
        (2, 10, 2),
        (2, 11, 1),
        (2, 11, 2),
        (2, 8, 1),
    ] {
        let bbox = [29, 48, 39, 78].map(|x| x * scale as i32);
        let dashes = |row: usize| (row + 15) % 21 < 14;
        let left = small_entry(dashes, true, pen, body, scale);
        let missing = small_entry(dashes, false, pen, body, scale);
        assert_eq!(
            (left, missing),
            (vec![("٢".into(), bbox)], vec![]),
            "pen {pen}, body {body}, scale {scale}"
        );
    }
}

#[test]
fn widely_spaced_dashes_do_not_join_two_cells() {
    // Start a full dash at row 48. At pitch 31 both outer dashes are clipped.
    for pitch in [31, 32] {
        let dashes = |row: usize| (row + 2 * pitch - 48) % pitch < 16;
        let left = small_entry(dashes, true, 2, 20, 1);
        let missing = small_entry(dashes, false, 2, 20, 1);
        assert_eq!(
            (left, missing),
            (vec![("٢".into(), [29, 48, 39, 78])], vec![]),
            "pitch {pitch}"
        );
    }
}

#[test]
fn a_single_one_between_twos_can_still_complete_the_word() {
    // The full-height one gives a clear reading at both scales. With
    // a 14-row one doubled, the final ٢ falls below the fill threshold.
    for (pen, body, scale, height) in [
        (1, 36, 1, 14),
        (2, 10, 1, 14),
        (2, 10, 1, 16),
        (2, 10, 2, 16),
        (2, 20, 1, 16),
        (2, 8, 1, 14),
    ] {
        let bbox = [29, 48, 51 + pen as i32, 78].map(|x| x * scale as i32);
        assert_eq!(
            small_entry(
                |row| (48..48 + height).contains(&row),
                true,
                pen,
                body,
                scale
            ),
            [("٢١٢".into(), bbox)],
            "pen {pen}, body {body}, scale {scale}"
        );
    }
}

#[test]
fn aligned_stems_keep_their_ink_without_supplying_new_digits() {
    for pitch in [24, 32] {
        let mut page = vec![255; 80 * 4 * pitch];
        let tops = [0, pitch, 2 * pitch, 3 * pitch];
        for top in tops {
            for y in top..top + 16 {
                page[y * 80 + 40..][..2].fill(0);
            }
        }
        for contact in [false, true] {
            if contact {
                page[(pitch + 8) * 80 + 42..][..6].fill(0);
            }
            let stop = Stop::default();
            let ink = shapes::Ink::new(
                ArabicDigits::shared().unwrap(),
                &page,
                [80, 4 * pitch],
                3.,
                60.,
                stop,
            )
            .unwrap();
            let boxes: Vec<_> = ink.shapes.iter().map(|s| s.bbox).collect();
            let mut expected = tops.map(|y| [40, y as i32, 42, y as i32 + 16]);
            if contact {
                // The longer gaps allow no cutting, even at a contact.
                if pitch == 32 {
                    expected[1][2] = 48;
                } else {
                    expected[1] = [42, 32, 48, 33];
                }
            }
            assert_eq!(boxes, expected);
            assert!(numbers::find(&ink, 20., &[], stop).unwrap().is_empty());
        }
    }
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
