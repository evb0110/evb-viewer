//! Single Greek letters that look like Latin ones.
use evb_ocr_policy::{
    fusion::{self, Reading},
    Block, Line, Page, Paragraph, Script, Word,
};

/// One line per slice; words of a line stand at the same places in every reading.
fn reading(script: Script, language: &str, lines: &[&[(&str, f64)]]) -> Reading {
    let lines: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(row, words)| {
            let y = 100. + 60. * row as f64;
            Line {
                bbox: [0., y, 200. * words.len() as f64, y + 40.],
                lang: Some(language.into()),
                words: words
                    .iter()
                    .enumerate()
                    .filter(|(_, (text, _))| !text.is_empty())
                    .map(|(i, &(text, confidence))| Word {
                        text: text.into(),
                        bbox: [200. * i as f64, y, 200. * i as f64 + 150., y + 40.],
                        confidence,
                        lang: Some(language.into()),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }
        })
        .collect();
    let bbox = [0., 100., 2000., 1000.];
    Reading {
        script,
        languages: vec![language.into()],
        lexicon: None,
        pages: vec![Page {
            bbox: [0., 0., 2000., 1000.],
            width: 2000.,
            height: 1000.,
            blocks: vec![Block {
                bbox,
                paragraphs: vec![Paragraph {
                    bbox,
                    lang: Some(language.into()),
                    lines,
                    ..Default::default()
                }],
            }],
        }],
    }
}

fn fused(latin: &[&[(&str, f64)]], greek: &[&[(&str, f64)]]) -> Vec<String> {
    let latin = reading(Script::Latin, "eng", latin);
    let greek = reading(Script::Greek, "ell", greek);
    fusion::fuse(&[latin, greek])[0]
        .lines()
        .map(|l| {
            let words: Vec<_> = l.words.iter().map(|w| w.text.as_str()).collect();
            words.join(" ")
        })
        .collect()
}

#[test]
fn a_greek_letter_in_a_greek_line_stays_greek() {
    for (latin, greek) in [("n", "ἡ"), ("n", "η"), ("w", "ὦ"), ("o", "ὁ")] {
        assert_eq!(
            fused(
                &[&[("Kai", 30.), (latin, 96.), ("Cwn", 25.)]],
                &[&[("Καὶ", 95.), (greek, 88.), ("ζωὴ", 95.)]],
            ),
            [format!("Καὶ {greek} ζωὴ")]
        );
    }
}

#[test]
fn only_the_letter_of_a_label_may_change() {
    let read = |latin, greek| {
        fused(
            &[&[("Kai", 30.), (latin, 96.), ("Cwn", 25.)]],
            &[&[("Καὶ", 95.), (greek, 88.), ("ζωὴ", 95.)]],
        )
    };
    for (latin, greek, expected) in [
        ("a1", "α1", "α1"),
        ("(a1)", "(α1)", "(α1)"),
        ("n,", "η,", "η,"),
        // Another digit, sign or place: not the same print.
        ("a1", "α7", "a1"),
        ("a1", "α", "a1"),
        ("a1", "1α", "a1"),
        ("a-1", "α+1", "a-1"),
        ("n,", "η.", "n,"),
        // Too close to tell, or with an accent that no label has.
        ("u8", "υ8", "u8"),
        ("i7", "ἰ7", "i7"),
        ("w2", "ὦ2", "w2"),
        ("y", "γ", "y"),
    ] {
        assert_eq!(read(latin, greek), [format!("Καὶ {expected} ζωὴ")]);
    }
}

#[test]
fn a_doubtful_greek_letter_does_not_replace_a_clear_latin_one() {
    assert_eq!(
        fused(
            &[&[("Eotw", 30.), ("n", 96.), ("apiOu", 25.)]],
            &[&[("Έστω", 95.), ("η", 55.), ("αριθμός", 95.)]],
        ),
        ["Έστω n αριθμός"]
    );
}

#[test]
fn latin_text_keeps_its_letters_and_its_greek_symbols() {
    // Two lines of English make the page Latin, so that "a" before a Greek
    // word at the start of the third line stays the article.
    let english: &[(&str, f64)] = &[
        ("Ordinary", 96.),
        ("sentences", 96.),
        ("surround", 96.),
        ("a", 95.),
        ("symbol", 96.),
    ];
    let misread: &[(&str, f64)] = &[
        ("Οτάϊπαγν", 10.),
        ("8επίεπεε5", 10.),
        ("5υττουπὰ", 10.),
        ("α", 90.),
        ("8Υτηθοὶ", 10.),
    ];
    assert_eq!(
        fused(
            &[
                english,
                english,
                &[("a", 95.), ("Adyoc", 10.)],
                &[("Let", 96.), ("w", 85.), ("be", 96.)],
            ],
            &[
                misread,
                misread,
                &[("α", 90.), ("λόγος", 95.)],
                &[("Τεἰ", 10.), ("ω", 95.), ("θε", 10.)],
            ],
        ),
        [
            "Ordinary sentences surround a symbol",
            "Ordinary sentences surround a symbol",
            "a λόγος",
            "Let ω be",
        ]
    );
}
