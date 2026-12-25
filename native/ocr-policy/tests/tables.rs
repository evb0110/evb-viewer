//! Word order inside recognized tables.
use evb_ocr_policy::{
    layer::{Layer, LayerBlock, LayerLine, LayerWord},
    tables::{self, Assignment},
    Direction, Rect,
};

fn word(text: &str, bbox: Rect) -> LayerWord {
    LayerWord {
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
