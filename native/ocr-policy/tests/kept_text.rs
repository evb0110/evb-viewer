//! Recognized words must survive the merge of passes and of painted text.
use evb_ocr_policy::{
    fusion::{self, Reading},
    layer::{build, Layer},
    raster::Raster,
    Block, Line, Page, Paragraph, Rect, Script, Word,
};
use serde_json::json;

fn word(text: &str, bbox: Rect, confidence: f64) -> Word {
    Word {
        text: text.to_owned(),
        bbox,
        confidence,
        ..Word::default()
    }
}

fn hull(boxes: impl Iterator<Item = Rect>) -> Rect {
    boxes
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
        .unwrap()
}

/// One paragraph per block, one line per inner list.
fn page(blocks: Vec<Vec<Vec<Word>>>) -> Page {
    let blocks = blocks
        .into_iter()
        .map(|lines| {
            let lines: Vec<Line> = lines
                .into_iter()
                .map(|words| Line {
                    bbox: hull(words.iter().map(|w| w.bbox)),
                    words,
                    ..Line::default()
                })
                .collect();
            let bbox = hull(lines.iter().map(|l| l.bbox));
            Block {
                bbox,
                paragraphs: vec![Paragraph {
                    bbox,
                    lines,
                    ..Paragraph::default()
                }],
            }
        })
        .collect();
    Page {
        width: 2000.,
        height: 2000.,
        bbox: [0., 0., 2000., 2000.],
        blocks,
    }
}

fn fuse(latin: Page, cyrillic: Page) -> Vec<String> {
    let reading = |script, language: &str, page| Reading {
        script,
        languages: vec![language.to_owned()],
        lexicon: None,
        pages: vec![page],
    };
    let fused = fusion::fuse(&[
        reading(Script::Latin, "eng", latin),
        reading(Script::Cyrillic, "rus", cyrillic),
    ]);
    fused[0]
        .lines()
        .map(|l| {
            l.words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[test]
fn keeps_an_amount_only_the_second_pass_reads_between_two_words() {
    let line = |middle: Option<(&str, f64)>, confidence| {
        let mut words = vec![word("Total", [100., 100., 200., 130.], confidence)];
        words.extend(middle.map(|(text, c)| word(text, [220., 100., 300., 130.], c)));
        words.push(word("paid", [320., 100., 400., 130.], confidence));
        page(vec![vec![words]])
    };
    let read = |text, confidence| fuse(line(None, 95.), line(Some((text, confidence)), 20.));

    assert_eq!(read("1,250", 90.), ["Total 1,250 paid"]);
    assert_eq!(read("1,250", 65.), ["Total 1,250 paid"]);
    let competing = |a, b, other| fuse(line(Some(("13.45", a)), 95.), line(Some((other, b)), 20.));
    assert_eq!(competing(8., 97., "73.45"), ["Total 73.45 paid"]);
    assert_eq!(competing(97., 8., "73.45"), ["Total 13.45 paid"]);
    assert_eq!(competing(91., 95., "73.45"), ["Total 13.45 paid"]);
    assert_eq!(competing(8., 97., "73,45"), ["Total 13.45 paid"]);
    // Rules, specks and commas are still no text.
    assert_eq!(read("|", 90.), ["Total paid"]);
    assert_eq!(read("7", 90.), ["Total paid"]);
    assert_eq!(read("11", 55.), ["Total paid"]);
}

#[test]
fn an_empty_latin_pass_does_not_erase_a_clear_reference() {
    let reference = [100., 100., 250., 140.];
    let hebrew = page(vec![vec![vec![
        word("שלום", [300., 100., 400., 140.], 95.),
        word("ABC", reference, 95.),
    ]]]);
    let pass = |script, language: &str, page| Reading {
        script,
        languages: vec![language.into()],
        pages: vec![page],
        lexicon: None,
    };
    let mut passes = [
        pass(Script::Hebrew, "heb", hebrew),
        pass(Script::Latin, "eng", page(vec![])),
    ];
    for _ in 0..2 {
        let result = fusion::fuse(&passes);
        let words: Vec<_> = result[0].words().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["שלום", "ABC"]);
        assert_eq!(result[0].words().nth(1).unwrap().bbox, reference);
        passes.reverse();
    }
}

#[test]
fn keeps_a_heading_over_two_columns_that_only_the_second_pass_reads() {
    let columns = |y: f64| {
        [100., 1100.].map(|x| {
            (0..6)
                .map(|i| {
                    let top = y + f64::from(i) * 50.;
                    vec![word("column text", [x, top, x + 800., top + 30.], 95.)]
                })
                .collect::<Vec<_>>()
        })
    };
    let heading = vec![
        word("Отчёт", [500., 100., 800., 160.], 92.),
        word("ежегодного", [820., 100., 1180., 160.], 92.),
        word("собрания", [1200., 100., 1500., 160.], 92.),
    ];
    let [left, right] = columns(300.);
    let lines = fuse(page(vec![left, right]), page(vec![vec![heading.clone()]]));
    assert_eq!(lines[0], "Отчёт ежегодного собрания");
    assert_eq!(lines.len(), 13);

    // A misreading that joins both columns on a row of text stays out.
    let [left, right] = columns(85.);
    let wide = page(vec![vec![vec![word(
        "Отчёт",
        [150., 85., 1850., 115.],
        92.,
    )]]]);
    assert!(!fuse(page(vec![left, right]), wide)
        .iter()
        .any(|l| l.contains("Отчёт")));
}

#[test]
fn a_small_painted_mark_does_not_drop_the_word_it_touches() {
    let raster: Raster = serde_json::from_value(json!({"width": 1000, "height": 1000})).unwrap();
    let pages = [page(vec![vec![vec![word(
        "committee",
        [100., 100., 300., 140.],
        95.,
    )]]])];
    let words = |painted: &[Rect]| {
        let layer: Layer = build(&pages, &raster, &Default::default(), painted);
        layer.blocks.iter().flat_map(|b| &b.lines).count()
    };
    let mark = [0.29, 0.095, 0.305, 0.115];
    assert_eq!(words(&[mark]), 1);
    // Simulated bold paints the same mark several times.
    assert_eq!(words(&[mark; 20]), 1);
    // The painted copy of the word, whole or glyph by glyph, still replaces it.
    assert_eq!(words(&[[0.1, 0.09, 0.3, 0.15]]), 0);
    let glyphs: Vec<Rect> = (0..9)
        .map(|i| {
            let x = 0.1 + f64::from(i) * 0.022;
            [x, 0.1, x + 0.02, 0.14]
        })
        .collect();
    assert_eq!(words(&glyphs), 0);
}

#[test]
fn a_word_with_one_readable_letter_is_not_added_again() {
    let raster: Raster = serde_json::from_value(json!({"width": 1000, "height": 1000})).unwrap();
    let pages = [page(vec![vec![vec![
        word("Mountain", [100., 100., 300., 140.], 95.),
        word("village", [320., 100., 460., 140.], 95.),
    ]]])];
    let words = |painted: Rect| {
        let mut layer: Layer = build(&pages, &raster, &Default::default(), &[painted]);
        layer.filter_partly_read(&[painted]);
        let words = layer.blocks.iter().flat_map(|b| &b.lines);
        words
            .flat_map(|l| &l.words)
            .map(|w| w.text.clone())
            .collect::<Vec<_>>()
    };
    // The capital, as high as its font.
    assert_eq!(words([0.1, 0.095, 0.13, 0.15]), ["village"]);
    // A raised footnote mark, and a letter between the words.
    assert_eq!(words([0.285, 0.09, 0.298, 0.115]), ["Mountain", "village"]);
    assert_eq!(words([0.302, 0.095, 0.316, 0.15]), ["Mountain", "village"]);
}
