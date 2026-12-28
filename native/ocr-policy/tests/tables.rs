//! Word order inside recognized tables.
use evb_ocr_policy::{
    layer::{Layer, LayerBlock, LayerLine, LayerWord},
    tables::{self, Assignment},
    Direction, Rect,
};

fn word(text: &str, bbox: Rect) -> LayerWord {
    LayerWord {
        confidence: 95.,
        text: text.into(),
        bbox,
        direction: Direction::Ltr,
        space_after: true,
    }
}

fn line(direction: Direction, angle: Option<f64>, words: Vec<LayerWord>) -> LayerLine {
    let bbox = words
        .iter()
        .map(|w| w.bbox)
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
        .unwrap();
    LayerLine {
        bbox,
        direction,
        text_angle: angle,
        words,
        ..LayerLine::default()
    }
}

fn layer(lines: Vec<LayerLine>) -> Layer {
    Layer {
        raster_width_px: 400.,
        raster_height_px: 400.,
        blocks: vec![LayerBlock {
            lines,
            ..LayerBlock::default()
        }],
        ..Layer::default()
    }
}

/// A 2 by 2 grid over the whole 400 px page.
fn grid() -> Vec<Assignment> {
    let cell = |row: u32, col: u32| {
        let (x, y) = (f64::from(col) * 0.5, f64::from(row) * 0.5);
        serde_json::json!({
            "row": row, "col": col, "rowSpan": 1, "colSpan": 1,
            "bbox": [x, y, x + 0.5, y + 0.5],
        })
    };
    serde_json::from_value(serde_json::json!([{
        "tableId": 1,
        "tableBbox": [0, 0, 1, 1],
        "grid": {
            "rows": 2, "cols": 2, "confidence": 0.9, "rowCuts": [], "colCuts": [],
            "cells": [cell(0, 0), cell(0, 1), cell(1, 0), cell(1, 1)],
        },
    }]))
    .unwrap()
}

fn cell_text(layer: &Layer, row: u32, col: u32) -> Vec<(String, Option<bool>)> {
    let block = layer
        .blocks
        .iter()
        .find(|b| {
            b.table_cell
                .as_ref()
                .is_some_and(|c| (c.row, c.col) == (row, col))
        })
        .unwrap();
    block
        .lines
        .iter()
        .map(|l| {
            let words: Vec<_> = l.words.iter().map(|w| w.text.as_str()).collect();
            (words.join(" "), l.paragraph_break)
        })
        .collect()
}

fn paragraph(mut line: LayerLine) -> LayerLine {
    line.paragraph_break = Some(true);
    line
}

#[test]
fn a_two_word_cell_stays_one_line_in_reading_order() {
    use Direction::{Ltr, Rtl};
    // The second word is taller, so its top lies above the first word's.
    let mut page = layer(vec![
        line(Ltr, None, vec![word("Name", [10., 10., 60., 30.])]),
        paragraph(line(
            Ltr,
            None,
            vec![
                word("net", [210., 18., 240., 30.]),
                word("Total", [250., 10., 300., 30.]),
            ],
        )),
        paragraph(line(
            Rtl,
            None,
            vec![
                word("סך", [150., 218., 180., 230.]),
                word("הכל", [100., 210., 140., 230.]),
            ],
        )),
        line(Ltr, None, vec![word("7", [210., 210., 220., 230.])]),
    ]);
    tables::apply(&mut page, &grid());
    assert_eq!(cell_text(&page, 0, 1), [("net Total".into(), None)]);
    assert_eq!(cell_text(&page, 1, 0), [("סך הכל".into(), None)]);
}

#[test]
fn separately_recognized_words_of_one_row_share_a_line() {
    use Direction::Ltr;
    let mut page = layer(vec![
        line(Ltr, None, vec![word("Name", [10., 10., 60., 30.])]),
        paragraph(line(Ltr, None, vec![word("Total", [250., 10., 300., 30.])])),
        paragraph(line(Ltr, None, vec![word("Net", [205., 12., 240., 30.])])),
        // A new row and paragraph of the same cell stays one.
        paragraph(line(Ltr, None, vec![word("below", [205., 60., 240., 80.])])),
        line(Ltr, None, vec![word("7", [210., 210., 220., 230.])]),
    ]);
    tables::apply(&mut page, &grid());
    assert_eq!(
        cell_text(&page, 0, 1),
        [("Net Total".into(), None), ("below".into(), Some(true))]
    );
}

#[test]
fn a_piece_between_two_words_of_a_row_joins_their_line() {
    use Direction::{Ltr, Rtl};
    let mut page = layer(vec![
        line(Ltr, None, vec![word("Name", [10., 10., 60., 30.])]),
        line(Ltr, None, vec![word("paid", [330., 10., 370., 30.])]),
        line(Ltr, None, vec![word("Total", [210., 11., 260., 31.])]),
        line(Ltr, None, vec![word("1,250", [270., 12., 320., 32.])]),
        line(Rtl, None, vec![word("ג", [20., 210., 40., 230.])]),
        line(Rtl, None, vec![word("א", [150., 211., 170., 231.])]),
        line(Rtl, None, vec![word("ב", [80., 212., 100., 232.])]),
    ]);
    tables::apply(&mut page, &grid());
    assert_eq!(cell_text(&page, 0, 1), [("Total 1,250 paid".into(), None)]);
    assert_eq!(cell_text(&page, 1, 0), [("א ב ג".into(), None)]);
}

#[test]
fn latin_words_in_a_right_to_left_cell_keep_their_order() {
    use Direction::{Ltr, Rtl};
    let mut page = layer(vec![
        line(
            Rtl,
            None,
            vec![
                word("תוכנת", [150., 10., 190., 30.]),
                word("Open", [60., 10., 100., 30.]),
                word("Office", [105., 10., 145., 30.]),
            ],
        ),
        line(Ltr, None, vec![word("7", [210., 210., 220., 230.])]),
    ]);
    tables::apply(&mut page, &grid());
    assert_eq!(cell_text(&page, 0, 0), [("תוכנת Open Office".into(), None)]);
}

/// The lines of a cell that was recognized in the given pieces.
fn pieces(lines: Vec<LayerLine>) -> Vec<String> {
    let mut page = layer(lines);
    page.blocks[0].lines.push(line(
        Direction::Ltr,
        None,
        vec![word("7", [210., 210., 220., 230.])],
    ));
    tables::apply(&mut page, &grid());
    cell_text(&page, 0, 0).into_iter().map(|l| l.0).collect()
}

/// `תוכנת Microsoft Suite` as it stands on the page, with a gap before `Suite`.
fn suite(y: f64) -> LayerLine {
    line(
        Direction::Rtl,
        None,
        vec![
            word("תוכנת", [150., y, 190., y + 20.]),
            word("Microsoft", [10., y, 60., y + 20.]),
            word("Suite", [115., y, 145., y + 20.]),
        ],
    )
}

fn piece(direction: Direction, text: &str, left: f64, right: f64) -> LayerLine {
    line(direction, None, vec![word(text, [left, 11., right, 31.])])
}

#[test]
fn a_piece_inside_a_latin_run_of_a_right_to_left_cell_follows_that_run() {
    use Direction::Ltr;
    let whole = ["תוכנת Microsoft Office Suite"];
    // The piece can come after or before the rest of the line.
    for y in [10., 12.] {
        assert_eq!(
            pieces(vec![suite(y), piece(Ltr, "Office", 65., 105.)]),
            whole
        );
    }
}

#[test]
fn a_piece_at_the_edge_of_a_run_joins_the_words_of_its_script() {
    use Direction::{Ltr, Rtl};
    let start = || {
        line(
            Rtl,
            None,
            vec![
                word("תוכנת", [150., 10., 190., 30.]),
                word("Office", [60., 10., 100., 30.]),
            ],
        )
    };
    for (direction, text, left, right, whole) in [
        (Ltr, "Suite", 105., 145., "תוכנת Office Suite"),
        (Rtl, "של", 105., 145., "תוכנת של Office"),
        (Ltr, "Microsoft", 10., 55., "תוכנת Microsoft Office"),
        (Rtl, "חדשה", 10., 55., "תוכנת Office חדשה"),
    ] {
        assert_eq!(
            pieces(vec![start(), piece(direction, text, left, right)]),
            [whole]
        );
    }
    let mixed = line(
        Ltr,
        None,
        vec![
            word("Say", [10., 10., 40., 30.]),
            word("שלום", [120., 10., 150., 30.]),
            word("רב", [50., 10., 70., 30.]),
            word("twice", [155., 10., 190., 30.]),
        ],
    );
    assert_eq!(
        pieces(vec![mixed, piece(Rtl, "לך", 80., 110.)]),
        ["Say שלום לך רב twice"]
    );
}

#[test]
fn a_piece_without_a_certain_place_stays_apart() {
    use Direction::{Ltr, Rtl};
    let whole = "תוכנת Microsoft Suite";
    // A number can belong to either script, and a Hebrew word does not split a Latin run.
    for (direction, text) in [(Ltr, "365"), (Rtl, "של")] {
        assert_eq!(
            pieces(vec![suite(10.), piece(direction, text, 70., 105.)]),
            [whole, text]
        );
    }
    // Nothing says which of the two scripts comes first.
    assert_eq!(
        pieces(vec![
            piece(Rtl, "תוכנת", 150., 190.),
            piece(Ltr, "Office", 60., 100.),
        ])
        .len(),
        2
    );
    // A number beside words of one script follows them.
    assert_eq!(
        pieces(vec![
            piece(Rtl, "מחיר", 150., 190.),
            piece(Ltr, "1,250", 60., 100.),
        ]),
        ["מחיר 1,250"]
    );
}

#[test]
fn numbers_side_by_side_in_a_right_to_left_cell_stay_apart() {
    use Direction::{Ltr, Rtl};
    // `טלפון` on the right, then a number, with room on both sides of it.
    let row = |number: &str| {
        line(
            Rtl,
            None,
            vec![
                word("טלפון", [150., 10., 190., 30.]),
                word(number, [60., 10., 100., 30.]),
            ],
        )
    };
    for (first, second) in [("1234567", "02"), ("02", "1234567"), ("١٢٣٤", "٠٢")] {
        for (left, right) in [(10., 50.), (105., 145.)] {
            for direction in [Ltr, Rtl] {
                assert_eq!(
                    pieces(vec![row(first), piece(direction, second, left, right)]),
                    [format!("טלפון {first}"), second.to_string()]
                );
            }
        }
    }
    // A piece that only touches the number with a number of its own.
    let own = |left: &str, right: &str| {
        line(
            Rtl,
            None,
            vec![
                word(right, [32., 11., 52., 31.]),
                word(left, [10., 11., 28., 31.]),
            ],
        )
    };
    assert_eq!(
        pieces(vec![row("1234567"), own("בית", "02")]),
        ["טלפון 1234567", "02 בית"]
    );
    assert_eq!(
        pieces(vec![row("1234567"), own("02", "בית")]),
        ["טלפון 1234567 בית 02"]
    );
}

#[test]
fn a_number_beside_a_word_or_in_a_latin_row_joins_it() {
    use Direction::{Ltr, Rtl};
    let hebrew = || {
        line(
            Rtl,
            None,
            vec![
                word("מחיר", [150., 10., 190., 30.]),
                word("כולל", [60., 10., 100., 30.]),
            ],
        )
    };
    for (left, right, whole) in [
        (10., 50., "מחיר כולל 1,250"),
        (105., 145., "מחיר 1,250 כולל"),
    ] {
        assert_eq!(
            pieces(vec![hebrew(), piece(Ltr, "1,250", left, right)]),
            [whole]
        );
    }
    let latin = || {
        line(
            Ltr,
            None,
            vec![
                word("Phone", [10., 10., 50., 30.]),
                word("02", [100., 10., 140., 30.]),
            ],
        )
    };
    for (left, right, whole) in [
        (145., 190., "Phone 02 1234567"),
        (55., 95., "Phone 1234567 02"),
    ] {
        assert_eq!(
            pieces(vec![latin(), piece(Ltr, "1234567", left, right)]),
            [whole]
        );
    }
}

/// Every line of five words in two scripts, with one word recognized apart:
/// the cell holds the text in its order, or the word on a line of its own.
#[test]
fn a_word_recognized_apart_never_changes_the_order_of_a_line() {
    use Direction::{Ltr, Rtl};
    const LATIN: [&str; 5] = ["one", "two", "three", "four", "five"];
    const HEBREW: [&str; 5] = ["אחת", "שתיים", "שלוש", "ארבע", "חמש"];
    let mut joined = 0;
    for case in 0..64_usize {
        let base = if case < 32 { Ltr } else { Rtl };
        let script = |i: usize| if case >> i & 1 == 0 { Ltr } else { Rtl };
        let text = |i: usize| {
            if script(i) == Ltr {
                LATIN[i]
            } else {
                HEBREW[i]
            }
        };
        // Left to right on the page: runs in the line's direction, words in their own.
        let mut runs: Vec<Vec<usize>> = vec![];
        for i in 0..5 {
            match runs.last_mut().filter(|run| script(run[0]) == script(i)) {
                Some(run) => run.push(i),
                None => runs.push(vec![i]),
            }
        }
        for run in runs.iter_mut().filter(|run| script(run[0]) == Rtl) {
            run.reverse();
        }
        if base == Rtl {
            runs.reverse();
        }
        let seen = runs.concat();
        let at = |i: usize| {
            let x = 5. + 38. * seen.iter().position(|&s| s == i).unwrap() as f64;
            word(text(i), [x, 10., x + 30., 30.])
        };
        let full = (0..5).map(text).collect::<Vec<_>>().join(" ");
        for apart in 0..5 {
            let rest: Vec<_> = (0..5).filter(|&i| i != apart).collect();
            let kept = rest.iter().map(|&i| text(i)).collect::<Vec<_>>().join(" ");
            for up in [-1., 1.] {
                let mut lone = at(apart);
                lone.bbox[1] += up;
                lone.bbox[3] += up;
                let mut got = pieces(vec![
                    line(base, None, rest.iter().map(|&i| at(i)).collect()),
                    line(script(apart), None, vec![lone]),
                ]);
                got.sort();
                let mut separate = vec![kept.clone(), text(apart).to_string()];
                separate.sort();
                if got == [full.clone()] {
                    joined += 1;
                } else {
                    assert_eq!(got, separate, "{base:?}: {full}");
                }
            }
        }
    }
    // The others stay apart: a rest of one script that does not show the direction
    // of the line, or a word that would split a run.
    assert_eq!(joined, 560, "of 640 joined");
}

/// Two words read upwards: the first stands below the second.
fn upwards(x: f64, first: &str, second: &str) -> LayerLine {
    line(
        Direction::Ltr,
        Some(90.),
        vec![
            word(first, [x, 100., x + 20., 180.]),
            word(second, [x, 20., x + 20., 90.]),
        ],
    )
}

#[test]
fn a_sideways_heading_cell_keeps_its_word_order() {
    use Direction::Ltr;
    let row = |y: f64| {
        line(
            Ltr,
            None,
            ["one", "two", "three"]
                .iter()
                .zip([210., 260., 310.])
                .map(|(t, x)| word(t, [x, y, x + 40., y + 20.]))
                .collect(),
        )
    };
    let mut page = layer(vec![
        upwards(20., "Gross", "weight"),
        upwards(50., "per", "unit"),
        row(20.),
        row(60.),
        row(220.),
    ]);
    tables::apply(&mut page, &grid());
    let lines: Vec<_> = cell_text(&page, 0, 0).into_iter().map(|l| l.0).collect();
    assert_eq!(lines, ["Gross weight", "per unit"]);
}

#[test]
fn sideways_lines_are_not_a_table() {
    let mut page = layer(
        [
            (20., "a", "b"),
            (60., "c", "d"),
            (220., "e", "f"),
            (260., "g", "h"),
        ]
        .map(|(x, a, b)| {
            let mut line = upwards(x, a, b);
            line.words[0].bbox[1] += 150.;
            line.words[0].bbox[3] += 150.;
            line.bbox[3] += 150.;
            line
        })
        .into(),
    );
    let before = page.text();
    tables::apply(&mut page, &grid());
    assert_eq!(page.text(), before);
    assert!(page.blocks.iter().all(|b| b.table_cell.is_none()));
}

#[test]
fn a_hebrew_ledger_reads_right_first_without_renumbering_cells() {
    let order = |labels: [&str; 2]| {
        let mut lines = vec![];
        for (y, label) in [10., 210.].into_iter().zip(labels) {
            let entry = |text, x| vec![word(text, [x, y, x + 30., y + 20.])];
            lines.push(line(Direction::Ltr, None, entry("12", 10.)));
            let direction = if label.is_ascii() {
                Direction::Ltr
            } else {
                Direction::Rtl
            };
            lines.push(line(direction, None, entry(label, 220.)));
        }
        let mut page = layer(lines);
        tables::apply(&mut page, &grid());
        let cells = page.blocks.iter().filter_map(|b| b.table_cell.as_ref());
        cells.map(|c| (c.row, c.col)).collect::<Vec<_>>()
    };
    let physical = [(0, 0), (0, 1), (1, 0), (1, 1)];
    assert_eq!(order(["ספר", "ספר"]), [(0, 1), (0, 0), (1, 1), (1, 0)]);
    assert_eq!(order(["Book", "Book"]), physical);
    assert_eq!(order(["ספר", "Book"]), physical);
    assert_eq!(order(["ספר Book", "ספר"]), physical);
    assert_eq!(order(["17", "23"]), physical);
}
