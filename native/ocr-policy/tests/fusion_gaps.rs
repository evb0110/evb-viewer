use evb_ocr_policy::{
    fusion::{self, Reading},
    Block, Direction, Line, Page, Paragraph, Rect, Script, Word,
};

fn word(text: &str, bbox: Rect, confidence: f64) -> Word {
    Word {
        text: text.to_owned(),
        bbox,
        confidence,
        ..Word::default()
    }
}

fn block(bbox: Rect, words: Vec<Word>) -> Block {
    Block {
        bbox,
        paragraphs: vec![Paragraph {
            bbox,
            lines: vec![Line {
                kind: "line".into(),
                bbox,
                words,
                ..Line::default()
            }],
            ..Paragraph::default()
        }],
    }
}

fn reading(script: Script, lang: &str, blocks: Vec<Block>) -> Reading {
    Reading {
        script,
        languages: vec![lang.to_owned()],
        pages: vec![Page {
            bbox: [0., 0., 600., 400.],
            width: 600.,
            height: 400.,
            blocks,
        }],
        lexicon: None,
    }
}

fn words(readings: &[Reading]) -> Vec<String> {
    fusion::fuse(readings)[0]
        .words()
        .map(|w| w.text.clone())
        .collect()
}

#[test]
fn retains_uncontested_numeric_reading_between_otherwise_complete_words() {
    let amount = [106., 20., 175., 50.];
    let line = [10., 20., 255., 50.];
    let fuse = |text, confidence, primary_amount| {
        let mut primary = vec![word("Balance", [10., 20., 90., 50.], 96.)];
        if primary_amount {
            primary.push(word(text, amount, 96.));
        }
        primary.push(word("due", [205., 20., 255., 50.], 96.));
        words(&[
            reading(Script::Latin, "eng", vec![block(line, primary)]),
            reading(
                Script::Greek,
                "ell",
                vec![block(amount, vec![word(text, amount, confidence)])],
            ),
        ])
    };
    assert_eq!(fuse("2,580.75", 98., true), ["Balance", "2,580.75", "due"]);
    for noise in [".", "---4...$€", "4,,5", "4.", "$$4"] {
        assert_eq!(fuse(noise, 98., false), ["Balance", "due"]);
    }
    assert_eq!(
        fuse("$2,580.75", 98., false),
        ["Balance", "$2,580.75", "due"]
    );
    assert_eq!(fuse("٢٬٥٨٠٫٧٥", 98., false), ["Balance", "٢٬٥٨٠٫٧٥", "due"]);
    assert_eq!(fuse("2,580.75", 20., false), ["Balance", "due"]);
    assert_eq!(fuse("2,580.75", 98., false), ["Balance", "2,580.75", "due"]);
}

#[test]
fn does_not_split_a_source_run_whose_recognizer_order_differs_from_geometry() {
    let line = [10., 20., 255., 50.];
    let amount = [106., 20., 175., 50.];
    for (script, lang, primary_direction, secondary_script, secondary_lang, texts) in [
        (
            Script::Latin,
            "eng",
            Direction::Ltr,
            Script::Greek,
            "ell",
            ["Balance", "due"],
        ),
        (
            Script::Hebrew,
            "heb",
            Direction::Rtl,
            Script::Arabic,
            "ara",
            ["שלום", "עולם"],
        ),
        (
            Script::Hebrew,
            "heb",
            Direction::Rtl,
            Script::Syriac,
            "syr",
            ["שלום", "עולם"],
        ),
    ] {
        for reverse in [false, true] {
            let mut primary = vec![
                word(texts[0], [10., 20., 90., 50.], 96.),
                word(texts[1], [205., 20., 255., 50.], 96.),
            ];
            if reverse {
                primary.reverse();
            }
            for w in &mut primary {
                w.direction = primary_direction;
            }
            let expected = primary.iter().map(|w| w.text.clone()).collect::<Vec<_>>();
            let mut source = block(line, primary);
            source.paragraphs[0].direction = primary_direction;
            source.paragraphs[0].lines[0].direction = primary_direction;
            for direction in [Direction::Ltr, Direction::Rtl] {
                let mut number = word("17", amount, 98.);
                number.direction = direction;
                let actual = words(&[
                    reading(script, lang, vec![source.clone()]),
                    reading(
                        secondary_script,
                        secondary_lang,
                        vec![block(amount, vec![number])],
                    ),
                ]);
                if primary_direction == Direction::Ltr && !reverse && direction == Direction::Ltr {
                    assert_eq!(actual, ["Balance", "17", "due"]);
                } else {
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
