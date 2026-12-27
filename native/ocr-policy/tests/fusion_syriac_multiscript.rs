//! Focused behavioral tests for multi-script Syriac body-line fusion.
use evb_ocr_policy::{
    fusion::{self, Reading},
    Block, Direction, Line, Page, Paragraph, Script, Word,
};

fn rtl_word(text: &str, left: f64, right: f64, confidence: f64, lang: &str) -> Word {
    Word {
        text: text.to_owned(),
        bbox: [left, 720.0, right, 780.0],
        confidence,
        direction: Direction::Rtl,
        cuts: None,
        lang: Some(lang.to_owned()),
    }
}

fn single_rtl_line_page(words: Vec<Word>, lang: &str) -> Page {
    let left = words
        .iter()
        .map(|w| w.bbox[0])
        .fold(f64::INFINITY, f64::min);
    let right = words
        .iter()
        .map(|w| w.bbox[2])
        .fold(f64::NEG_INFINITY, f64::max);
    let bbox = [left, 720.0, right, 780.0];
    Page {
        width: 2481.0,
        height: 3509.0,
        bbox: [0.0, 0.0, 2481.0, 3509.0],
        blocks: vec![Block {
            bbox,
            paragraphs: vec![Paragraph {
                bbox,
                direction: Direction::Rtl,
                lang: Some(lang.to_owned()),
                lines: vec![Line {
                    bbox,
                    direction: Direction::Rtl,
                    lang: Some(lang.to_owned()),
                    words,
                    ..Line::default()
                }],
            }],
        }],
    }
}

#[test]
fn protects_syriac_body_line_from_isolated_arabic_and_hebrew_misreadings() {
    // Models a 3-script RTL page (ara + heb + syr) where a Syriac line has four
    // strong Syriac words and two weak middle words that Arabic and Hebrew each
    // hallucinate with higher standalone confidence.
    let ara = Reading {
        script: Script::Arabic,
        languages: vec!["ara".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("كتاب", 2220.0, 2380.0, 58.0, "ara"),
                rtl_word("بيان", 2020.0, 2200.0, 76.0, "ara"),
                rtl_word("نص", 1930.0, 2008.0, 18.0, "ara"),
                rtl_word("سجل", 1745.0, 1913.0, 10.0, "ara"),
                rtl_word("في", 1559.0, 1727.0, 0.0, "ara"),
                rtl_word("وثيقة", 1328.0, 1542.0, 20.0, "ara"),
            ],
            "ara",
        )],
    };
    let heb = Reading {
        script: Script::Hebrew,
        languages: vec!["heb".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("ספר", 2220.0, 2380.0, 44.0, "heb"),
                rtl_word("בדיקה", 2020.0, 2200.0, 0.0, "heb"),
                rtl_word("דם", 1930.0, 2008.0, 62.0, "heb"),
                rtl_word("תעוד", 1745.0, 1913.0, 70.0, "heb"),
                rtl_word("קובץ", 1559.0, 1727.0, 33.0, "heb"),
                rtl_word("מסמך", 1328.0, 1542.0, 4.0, "heb"),
            ],
            "heb",
        )],
    };
    let syr = Reading {
        script: Script::Syriac,
        languages: vec!["syr".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("ܟܬܒܐ", 2220.0, 2380.0, 83.0, "syr"),
                rtl_word("ܡܫܬܡܥܐ", 2020.0, 2200.0, 34.0, "syr"),
                rtl_word("ܕܝܢ", 1930.0, 2008.0, 16.0, "syr"),
                rtl_word("ܡܠܬܐ", 1745.0, 1913.0, 77.0, "syr"),
                rtl_word("ܩܕܡܝ", 1559.0, 1727.0, 89.0, "syr"),
                rtl_word("ܣܦܪܝܐ", 1328.0, 1542.0, 81.0, "syr"),
            ],
            "syr",
        )],
    };

    let fused = fusion::fuse(&[ara, heb, syr]);
    let words: Vec<&Word> = fused[0].words().collect();
    assert_eq!(words.len(), 6);
    assert!(
        words.iter().all(|w| w.lang.as_deref() == Some("syr")),
        "expected all six words on the Syriac body line to stay Syriac, got: {:?}",
        words
            .iter()
            .map(|w| (w.lang.as_deref(), w.confidence))
            .collect::<Vec<_>>()
    );
}

#[test]
fn preserves_corroborated_non_syriac_phrase_and_high_confidence_insert_on_syriac_line() {
    // Enough strong Syriac letters (> 2 * other strong letters) so Syriac body
    // protection activates, while both the corroborated 2-word Arabic phrase
    // (>= 75 / >= 85) and the >= 90 Hebrew insert remain protected.
    let ara = Reading {
        script: Script::Arabic,
        languages: vec!["ara".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("كتاب", 2220.0, 2380.0, 20.0, "ara"),
                rtl_word("البيان", 2020.0, 2200.0, 88.0, "ara"),
                rtl_word("العربي", 1930.0, 2008.0, 82.0, "ara"),
                rtl_word("سجل", 1745.0, 1913.0, 10.0, "ara"),
                rtl_word("في", 1559.0, 1727.0, 0.0, "ara"),
                rtl_word("وثيقة", 1328.0, 1542.0, 20.0, "ara"),
                rtl_word("نص", 1100.0, 1300.0, 15.0, "ara"),
                rtl_word("قديم", 860.0, 1080.0, 12.0, "ara"),
                rtl_word("مهم", 620.0, 840.0, 10.0, "ara"),
            ],
            "ara",
        )],
    };
    let heb = Reading {
        script: Script::Hebrew,
        languages: vec!["heb".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("ספר", 2220.0, 2380.0, 10.0, "heb"),
                rtl_word("בדיקה", 2020.0, 2200.0, 5.0, "heb"),
                rtl_word("שלום", 1930.0, 2008.0, 5.0, "heb"),
                rtl_word("תעוד", 1745.0, 1913.0, 92.0, "heb"),
                rtl_word("קובץ", 1559.0, 1727.0, 10.0, "heb"),
                rtl_word("מסמך", 1328.0, 1542.0, 4.0, "heb"),
                rtl_word("קטע", 1100.0, 1300.0, 12.0, "heb"),
                rtl_word("ישן", 860.0, 1080.0, 8.0, "heb"),
                rtl_word("חדש", 620.0, 840.0, 6.0, "heb"),
            ],
            "heb",
        )],
    };
    let syr = Reading {
        script: Script::Syriac,
        languages: vec!["syr".to_owned()],
        lexicon: None,
        pages: vec![single_rtl_line_page(
            vec![
                rtl_word("ܟܬܒܐܩܕܡ", 2220.0, 2380.0, 86.0, "syr"),
                rtl_word("ܡܫܬܡܥܐ", 2020.0, 2200.0, 22.0, "syr"),
                rtl_word("ܕܝܢ", 1930.0, 2008.0, 18.0, "syr"),
                rtl_word("ܡܠܬܐ", 1745.0, 1913.0, 25.0, "syr"),
                rtl_word("ܩܕܡܝܬܐ", 1559.0, 1727.0, 89.0, "syr"),
                rtl_word("ܣܦܪܝܬܐ", 1328.0, 1542.0, 85.0, "syr"),
                rtl_word("ܡܟܬܒܢܐ", 1100.0, 1300.0, 88.0, "syr"),
                rtl_word("ܬܫܥܝܬܐ", 860.0, 1080.0, 87.0, "syr"),
                rtl_word("ܕܥܠܡܐܐ", 620.0, 840.0, 84.0, "syr"),
            ],
            "syr",
        )],
    };

    let fused = fusion::fuse(&[ara, heb, syr]);
    let langs: Vec<Option<&str>> = fused[0].words().map(|w| w.lang.as_deref()).collect();
    assert_eq!(
        langs,
        vec![
            Some("syr"),
            Some("ara"),
            Some("ara"),
            Some("heb"),
            Some("syr"),
            Some("syr"),
            Some("syr"),
            Some("syr"),
            Some("syr"),
        ]
    );
}
