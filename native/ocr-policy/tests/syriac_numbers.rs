//! Numbers of a Latin reference inside a Syriac line.
use evb_ocr_policy::{
    fusion::{self, Reading},
    Block, Line, Page, Paragraph, Script, Word,
};

/// One line of places. Several words in one place share its width.
fn reading(script: Script, lang: &str, places: &[&[(&str, f64)]]) -> Reading {
    let direction = script.direction();
    let bbox = [0., 100., 200. * places.len() as f64, 140.];
    let mut words = vec![];
    for (i, place) in places.iter().enumerate() {
        let width = 150. / place.len() as f64;
        for (j, &(text, confidence)) in place.iter().enumerate() {
            let left = 200. * i as f64 + width * j as f64;
            words.push(Word {
                text: text.into(),
                bbox: [left, 100., left + width, 140.],
                confidence,
                direction,
                cuts: None,
                lang: Some(lang.into()),
            });
        }
    }
    let line = Line {
        bbox,
        direction,
        lang: Some(lang.into()),
        words,
        ..Default::default()
    };
    Reading {
        script,
        languages: vec![lang.into()],
        lexicon: None,
        pages: vec![Page {
            bbox: [0., 0., 2000., 1000.],
            width: 2000.,
            height: 1000.,
            blocks: vec![Block {
                bbox,
                paragraphs: vec![Paragraph {
                    bbox,
                    direction,
                    lang: Some(lang.into()),
                    lines: vec![line],
                }],
            }],
        }],
    }
}

/// The third of five places, as each model read it.
fn third(latin: &[(&str, f64)], syriac: &[(&str, f64)]) -> String {
    let syriac = reading(
        Script::Syriac,
        "syr",
        &[
            &[("ܟܬܒܐ", 94.)],
            &[("ܡܠܦܢܐ", 93.)],
            syriac,
            &[("ܒܫܘܩܐ", 92.)],
            &[("ܡܠܬܐ", 91.)],
        ],
    );
    let latin = reading(
        Script::Latin,
        "eng",
        &[
            &[("ow", 19.)],
            &[("bl", 20.)],
            latin,
            &[("plo", 12.)],
            &[("woo", 12.)],
        ],
    );
    let page = &fusion::fuse(&[syriac, latin])[0];
    let words: Vec<_> = page
        .words()
        .filter(|w| (400. ..550.).contains(&w.bbox[0]))
        .map(|w| w.text.as_str())
        .collect();
    words.join(" ")
}

// Readings of real models, except where a comment says otherwise.
#[test]
fn a_clear_reference_keeps_its_letters_and_number() {
    for (latin, syriac) in [
        (("p.12", 84.), ("12.ܬ", 74.)),
        (("n.45", 82.), ("45.ܐ", 0.)),
        (("A3", 87.), ("ܕܬ", 65.)),
        (("Mt.5", 83.), ("5.£ܐܐ", 6.)),
        (("v.7", 86.), ("7.ܐ", 65.)),
    ] {
        assert_eq!(third(&[latin], &[syriac]), latin.0);
    }
}

#[test]
fn a_misread_syriac_word_stays_syriac() {
    for (latin, syriac) in [
        (("wa", 79.), ("ܝܘܚܢܢ", 78.)),
        (("am)", 72.), ("ܠܗܘܢ", 59.)),
        (("a1", 45.), ("ܗܘ", 42.)),
        (("a5", 64.), ("ܒ̈ܢܝ", 63.)),
        (("3a", 60.), ("ܟܕ", 63.)),
        // Not from a page: the closest a misread could come.
        (("a1", 70.), ("ܗܘ", 85.)),
        (("a1", 72.), ("ܗܘ", 65.)),
    ] {
        assert_eq!(third(&[latin], &[syriac]), syriac.0);
    }
}

#[test]
fn an_average_does_not_make_a_reference() {
    let clear = [("abcd", 95.), ("a1", 45.)];
    assert_eq!(third(&clear, &[("ܝܘܚܢܢ", 65.)]), "ܝܘܚܢܢ");
}

#[test]
fn a_badly_read_letter_does_not_hide_a_clear_syriac_word() {
    let words = third(&[("a1", 80.)], &[("ܗܘ", 85.), ("ܐ", 10.)]);
    assert!(words.contains("ܗܘ"), "{words}");
}
