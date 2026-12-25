//! Reading order beside a column gutter, and reading its two columns again.
use base64::{engine::general_purpose::STANDARD, Engine};
use evb_ml::page_layout::{ColumnGutter, PageLayoutAnalysis};
use evb_ocr_policy::{
    layer::{Layer, LayerBlock, LayerLine, LayerWord},
    layout::{self, Layout},
    Block, Direction, Line, Page, Paragraph, Rect, Word,
};

const SIZE: f64 = 1000.;

fn gutter(y_top: f32, y_bottom: f32) -> ColumnGutter {
    ColumnGutter {
        x: 0.5,
        y_top,
        y_bottom,
        confidence: 0.85,
    }
}

/// Lays out blocks given as text, box and number of lines, on a page of body text.
fn ordered(g: ColumnGutter, blocks: &[(&str, Rect, usize)]) -> Vec<String> {
    ordered_by(vec![g], blocks)
}

fn ordered_by(column_gutters: Vec<ColumnGutter>, blocks: &[(&str, Rect, usize)]) -> Vec<String> {
    // The first of nine channels is body text.
    let mut grid = vec![0; 2 * 2 * 9];
    grid[..4].fill(255);
    let analysis = PageLayoutAnalysis {
        grid_width: 2,
        grid_height: 2,
        role_grid_base64: STANDARD.encode(grid),
        column_gutters,
        table_boxes: vec![],
        figure_boxes: vec![],
    };
    let mut layer = Layer {
        raster_width_px: SIZE,
        raster_height_px: SIZE,
        blocks: blocks
            .iter()
            .map(|&(text, [l, t, r, b], lines)| LayerBlock {
                lines: (0..lines)
                    .map(|i| {
                        let step = (b - t) / lines as f64;
                        let bbox = [l, t + step * i as f64, r, t + step * (i + 1) as f64];
                        LayerLine {
                            bbox,
                            words: vec![LayerWord {
                                text: text.into(),
                                bbox,
                                direction: Direction::Ltr,
                                space_after: true,
                            }],
                            ..Default::default()
                        }
                    })
                    .collect(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    Layout::new(&analysis, SIZE, SIZE)
        .unwrap()
        .apply(&mut layer);
    layer
        .blocks
        .iter()
        .map(|b| b.lines[0].words[0].text.clone())
        .collect()
}

#[test]
fn a_gutter_orders_only_the_text_beside_it() {
    // Two rows of form fields, then two columns.
    let order = ordered(
        gutter(0.4, 0.9),
        &[
            ("Name", [100., 100., 400., 120.], 1),
            ("Date", [600., 98., 900., 118.], 1),
            ("City", [100., 140., 400., 160.], 1),
            ("Code", [600., 138., 900., 158.], 1),
            ("right", [550., 400., 900., 500.], 5),
            ("left", [100., 405., 450., 505.], 5),
            ("left again", [100., 600., 450., 700.], 5),
        ],
    );
    assert_eq!(
        order,
        [
            "Name",
            "Date",
            "City",
            "Code",
            "left",
            "left again",
            "right"
        ]
    );
}

#[test]
fn paragraphs_past_a_faint_gutter_end_stay_in_their_column() {
    let order = ordered(
        gutter(0.2, 0.5),
        &[
            ("L1", [100., 200., 450., 400.], 5),
            ("R1", [550., 200., 900., 400.], 5),
            ("L2", [100., 560., 450., 760.], 5),
            ("R2", [550., 560., 900., 760.], 5),
        ],
    );
    assert_eq!(order, ["L1", "L2", "R1", "R2"]);
}

#[test]
fn a_last_row_past_the_gutter_end_stays_in_its_column() {
    let order = ordered(
        gutter(0.2, 0.5),
        &[
            ("left", [100., 200., 450., 500.], 9),
            ("12.50", [100., 505., 450., 535.], 1),
            ("right", [550., 200., 900., 500.], 9),
            ("48.00", [550., 505., 900., 535.], 1),
            ("Total", [100., 580., 450., 610.], 1),
            ("60.50", [550., 580., 900., 610.], 1),
        ],
    );
    assert_eq!(order, ["left", "12.50", "right", "48.00", "Total", "60.50"]);
}

#[test]
fn an_address_above_the_columns_does_not_join_them() {
    let order = ordered(
        gutter(0.4, 0.8),
        &[
            ("Address", [100., 100., 400., 190.], 3),
            ("Date", [600., 100., 900., 120.], 1),
            ("Subject", [100., 240., 400., 260.], 1),
            ("Office", [600., 240., 900., 260.], 1),
            ("left", [100., 400., 450., 800.], 9),
            ("right", [550., 400., 900., 800.], 9),
        ],
    );
    assert_eq!(
        order,
        ["Address", "Date", "Subject", "Office", "left", "right"]
    );
}

/// Gutters after one and two thirds of the page, the second one surer.
fn thirds() -> Vec<ColumnGutter> {
    [(0.33, 0.8), (0.66, 0.85)]
        .map(|(x, confidence)| ColumnGutter {
            x,
            confidence,
            ..gutter(0.2, 0.8)
        })
        .into()
}

#[test]
fn three_columns_are_read_one_after_the_other() {
    // The scan leans, so each column begins a little above the one before it.
    let columns = [[50., 310.], [350., 640.], [680., 950.]];
    let page = |names: [&'static str; 6]| {
        let mut blocks = vec![];
        for (i, name) in names.into_iter().enumerate() {
            let [l, r] = columns[i / 2];
            let top = 200. + 300. * (i % 2) as f64 - 3. * (i / 2) as f64;
            blocks.push((name, [l, top, r, top + 250.], 9));
        }
        ordered_by(thirds(), &blocks)
    };
    let latin = ["A1", "A2", "B1", "B2", "C1", "C2"];
    assert_eq!(page(latin), latin);
    // Hebrew begins with the right column.
    let hebrew = [
        "\u{5d2}1", "\u{5d2}2", "\u{5d1}1", "\u{5d1}2", "\u{5d0}1", "\u{5d0}2",
    ];
    let [c1, c2, b1, b2, a1, a2] = hebrew;
    assert_eq!(page(hebrew), [a1, a2, b1, b2, c1, c2]);
}

#[test]
fn a_heading_over_two_of_three_columns_stands_before_both() {
    let first_surer = {
        let mut gutters = thirds();
        gutters[0].confidence = 0.9;
        gutters
    };
    let order = ordered_by(
        first_surer,
        &[
            ("A", [50., 200., 310., 750.], 9),
            ("Heading", [350., 200., 950., 240.], 1),
            ("B", [350., 260., 640., 750.], 9),
            ("C", [680., 255., 950., 750.], 9),
        ],
    );
    assert_eq!(order, ["A", "Heading", "B", "C"]);
}

#[test]
fn a_gutter_that_the_text_of_a_column_crosses_parts_no_columns() {
    let local = [(0.5, 0.2, 0.9, 0.85), (0.66, 0.1, 0.25, 0.6)]
        .map(|(x, y_top, y_bottom, confidence)| ColumnGutter {
            x,
            confidence,
            ..gutter(y_top, y_bottom)
        })
        .into();
    let order = ordered_by(
        local,
        &[
            ("A", [50., 250., 480., 900.], 9),
            ("B1", [520., 250., 950., 450.], 9),
            ("Heading", [680., 470., 800., 490.], 1),
            ("B2", [520., 500., 950., 900.], 9),
        ],
    );
    assert_eq!(order, ["A", "B1", "Heading", "B2"]);
}

fn line(words: &[(&str, Rect, f64)]) -> Line {
    let words: Vec<_> = words
        .iter()
        .map(|&(text, bbox, confidence)| Word {
            text: text.into(),
            bbox,
            confidence,
            ..Default::default()
        })
        .collect();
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
    Line {
        bbox,
        words,
        ..Default::default()
    }
}

fn page(lines: Vec<Line>) -> Vec<Page> {
    vec![Page {
        width: SIZE,
        height: SIZE,
        blocks: vec![Block {
            paragraphs: vec![Paragraph {
                lines,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }]
}

fn replaced(full: Vec<Line>, left: Vec<Line>, right: Vec<Line>) -> Vec<String> {
    let mut pages = page(full);
    let g = gutter(0.2, 0.8);
    layout::replace_columns(&mut pages, page(left), page(right), &g, SIZE, SIZE);
    pages
        .iter()
        .flat_map(Page::lines)
        .map(|l| {
            let words: Vec<_> = l.words.iter().map(|w| w.text.as_str()).collect();
            words.join(" ")
        })
        .collect()
}

fn row(l: f64, r: f64, y: f64) -> Rect {
    [l, y, r, y + 30.]
}

#[test]
fn a_row_of_numbers_the_columns_missed_stays() {
    let full = vec![
        line(&[
            ("Alpha", row(100., 260., 300.), 90.),
            ("Beta", row(600., 760., 300.), 90.),
        ]),
        line(&[
            ("12.50", row(100., 200., 400.), 92.),
            ("48.00", row(600., 700., 400.), 92.),
            // Specks, and a guess the second reading did not confirm.
            ("|", row(498., 502., 400.), 95.),
            ("7", row(300., 310., 400.), 20.),
        ]),
        line(&[
            ("Gamma", row(100., 260., 500.), 90.),
            ("Delta", row(600., 760., 500.), 90.),
        ]),
    ];
    let left = vec![
        line(&[("Alpha", row(101., 261., 301.), 95.)]),
        line(&[("Gamma", row(101., 261., 501.), 95.)]),
    ];
    let right = vec![
        line(&[("Beta", row(601., 761., 301.), 95.)]),
        line(&[("48.00", row(601., 701., 401.), 95.)]),
        line(&[("Delta", row(601., 761., 501.), 95.)]),
    ];
    assert_eq!(
        replaced(full, left, right),
        ["Alpha", "12.50", "Gamma", "Beta", "48.00", "Delta"]
    );
}

#[test]
fn a_label_beside_the_gutter_end_is_not_doubled() {
    let full = vec![
        line(&[("Label", row(100., 260., 180.), 90.)]),
        line(&[
            ("Alpha", row(100., 260., 300.), 90.),
            ("Beta", row(600., 760., 300.), 90.),
        ]),
    ];
    let right = || vec![line(&[("Beta", row(600., 760., 300.), 95.)])];
    // The middle of the label is at 195, just above the gutter. The crop sees it
    // there, or a little lower and so beside the gutter.
    for y in [181., 188.] {
        let left = vec![
            line(&[("Label", row(100., 260., y), 95.)]),
            line(&[("Alpha", row(100., 260., 300.), 95.)]),
        ];
        assert_eq!(
            replaced(full.clone(), left, right()),
            ["Label", "Alpha", "Beta"],
            "label read at {y}"
        );
    }
}

#[test]
fn only_one_print_with_two_spellings_is_one_word() {
    // The page keeps the first word, above the gutter. The crop reads the second
    // beside it, with its middle at 200 or lower.
    let label = row(100., 260., 180.);
    let both = |kept: (&str, Rect), read: (&str, Rect)| {
        let beta = |c| ("Beta", row(600., 760., 300.), c);
        let full = vec![
            line(&[(kept.0, kept.1, 90.)]),
            line(&[("Alpha", row(100., 260., 300.), 90.), beta(90.)]),
        ];
        let left = vec![
            line(&[(read.0, read.1, 95.)]),
            line(&[("Alpha", row(100., 260., 300.), 95.)]),
        ];
        let lines = replaced(full, left, vec![line(&[beta(95.)])]);
        assert_eq!(lines[0], kept.0);
        lines.contains(&read.0.to_owned())
    };
    assert!(!both(("Label", label), ("Labe1", row(100., 260., 188.))));
    assert!(!both(("Label", label), ("Labe1", row(97., 266., 186.))));
    for (kept, read) in [
        // The line below, closer than any print, and the same with short words.
        (("Label", label), ("Lower", row(100., 260., 194.))),
        (("no", row(100., 130., 180.)), ("to", row(100., 130., 194.))),
        // Neighbours whose boxes touch.
        (("I", row(100., 110., 180.)), ("am", row(106., 140., 188.))),
        (("a", row(100., 115., 180.)), ("b", row(107., 122., 188.))),
        // A raised sign that the page read, and a lowered one in the crop.
        (
            ("2", [250., 178., 262., 192.]),
            ("Label", row(100., 262., 186.)),
        ),
        (("Label", label), ("2", [250., 194., 262., 208.])),
        // A part of a word.
        (("Label", label), ("La", row(100., 165., 186.))),
    ] {
        assert!(both(kept, read), "{read:?} was lost beside {kept:?}");
    }
}

#[test]
fn tight_lines_at_the_gutter_end_keep_all_their_words() {
    // The boxes of two lines overlap by a third, and the gutter begins between
    // their middles, at 200.
    let tall = |l: f64, r: f64, y: f64| [l, y, r, y + 40.];
    let first = ("First", tall(100., 260., 170.), 90.);
    let second = ("Second", tall(100., 260., 196.), 90.);
    let full = |second| {
        vec![
            line(&[first]),
            line(&[second]),
            line(&[
                ("Alpha", row(100., 260., 300.), 90.),
                ("Correspondence", row(600., 760., 300.), 90.),
            ]),
        ]
    };
    let right = || vec![line(&[("Correspondence", row(600., 760., 300.), 95.)])];
    let alpha = || line(&[("Alpha", row(100., 260., 300.), 95.)]);
    let all = ["First", "Second", "Alpha", "Correspondence"];
    // The columns read the second line again, or miss it.
    let again = vec![line(&[second]), alpha()];
    assert_eq!(replaced(full(second), again, right()), all);
    let lower = ("Second", tall(100., 260., 176.), 90.);
    let higher = ("First", tall(100., 260., 150.), 90.);
    let full = vec![
        line(&[higher]),
        line(&[lower]),
        line(&[
            ("Alpha", row(100., 260., 300.), 90.),
            ("Correspondence", row(600., 760., 300.), 90.),
        ]),
    ];
    // Both stand above the gutter now, and only the columns read the third.
    let again = vec![line(&[("Third", tall(100., 260., 202.), 95.)]), alpha()];
    assert_eq!(
        replaced(full, again, right()),
        ["First", "Second", "Third", "Alpha", "Correspondence"]
    );
}

#[test]
fn a_line_the_columns_missed_between_tight_lines_stays() {
    let tall = |l: f64, r: f64, y: f64| [l, y, r, y + 40.];
    let full = vec![
        line(&[
            ("Alpha", tall(100., 260., 300.), 90.),
            ("Beta", tall(600., 760., 300.), 90.),
        ]),
        line(&[("12.50", tall(100., 260., 326.), 90.)]),
        line(&[("Gamma", tall(100., 260., 352.), 90.)]),
    ];
    let left = vec![
        line(&[("Alpha", tall(100., 260., 300.), 95.)]),
        line(&[("Gamma", tall(100., 260., 352.), 95.)]),
    ];
    let right = vec![line(&[("Beta", tall(600., 760., 300.), 95.)])];
    assert_eq!(
        replaced(full, left, right),
        ["Alpha", "12.50", "Gamma", "Beta"]
    );
}
