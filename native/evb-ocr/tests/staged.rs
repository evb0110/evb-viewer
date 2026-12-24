//! Run with --features staged-models after staging the production model set.
#![cfg(feature = "staged-models")]

use evb_ocr::{Image, ImageRef, Model, Options, Quality, Recognizer};
use evb_raster_io::{decode_png_gray, DecodeLimits};
use std::path::PathBuf;

fn model_path(code: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../resources/tesseract/tessdata")
        .join(format!("{code}.traineddata"))
}

#[test]
fn all_pinned_models_load() {
    for code in "ara bul ces dan deu ell eng fin fra grc heb hrv hun ind isl ita ita_old kat kmr lat lat_dictionary lav lit nld nor pol por ron rus slk spa sqi srp swe syr tur ukr vie".split_whitespace() {
        Model::from_path(code, model_path(code)).unwrap_or_else(|e| panic!("{code}: {e}"));
    }
}

#[test]
fn recognition_matches_the_host_parity_crop() {
    // Same input as tests/integration/wasm/tesseractHostParity.test.ts.
    let png = include_bytes!("../../scan-cleanup/tests/fixtures/rescue/line-03-long-word.png");
    let gray = decode_png_gray(
        &png[..],
        DecodeLimits {
            max_pixels: 1_000_000,
            max_dimension: 10_000,
            max_compressed_bytes: png.len(),
        },
    )
    .unwrap();
    let image = || Image::Gray {
        width: 420,
        height: gray.height(),
        data: (0..gray.height())
            .flat_map(|row| &gray.row(row)[..420])
            .copied()
            .collect(),
    };
    let path = model_path("eng");
    for characters in [false, true] {
        let model = if characters {
            Model::from_bytes("eng", &std::fs::read(&path).unwrap()).unwrap()
        } else {
            Model::from_path("eng", &path).unwrap()
        };
        let engine = Recognizer::new(
            vec![model],
            Options {
                characters,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(engine
            .recognize(Image::Gray {
                width: 420,
                height: gray.height(),
                data: vec![0; 420]
            })
            .is_err());
        let result = engine.recognize_page(image()).unwrap();
        let projected = result.page.lines().next().unwrap();
        assert_eq!(projected.words[0].text, "griechische");
        assert_eq!(projected.words[0].confidence, 92.);
        assert_eq!(projected.words[0].bbox, [15., 13., 213., 54.]);
        let baseline = projected.baseline.unwrap();
        assert_eq!((baseline.slope, baseline.intercept), (-0.002, -9.));
        if characters {
            let glyph = &result.glyphs[0].words[0].chars[0];
            assert_eq!(glyph.text, "g");
            assert_eq!(glyph.choices[0].0, "g");
        } else {
            assert!(result.glyphs.is_empty());
        }
        {
            let lines = engine.recognize(image()).unwrap();
            assert_eq!(lines.len(), 1);
            let line = &lines[0];
            assert!(!line.rtl);
            assert_eq!(line.words.len(), 2);
            let first = &line.words[0];
            assert_eq!(first.text, "griechische");
            assert_eq!(first.confidence, 92);
            let b = first.bbox;
            assert_eq!([b.left, b.top, b.right, b.bottom], [15, 13, 213, 54]);
            if characters {
                let g = &first.characters[0];
                assert_eq!(g.text, "g");
                assert_eq!(g.alternatives[0].0, "g");
                assert!((g.alternatives[0].1 - 94.33326).abs() < 0.01);
                assert_eq!(g.alternatives[1].0, "a");
            } else {
                assert!(first.characters.is_empty());
            }
        }
    }
}

#[test]
fn multi_lang_and_poor_scan_threads_are_bit_identical() {
    let strips: [&[u8]; 3] = [
        include_bytes!("../../scan-cleanup/tests/fixtures/rescue/line-01-mixed-stroke.png"),
        include_bytes!("../../scan-cleanup/tests/fixtures/rescue/line-02-body.png"),
        include_bytes!("../../scan-cleanup/tests/fixtures/rescue/line-03-long-word.png"),
    ];
    let decoded: Vec<_> = strips
        .iter()
        .map(|png| {
            decode_png_gray(
                *png,
                DecodeLimits {
                    max_pixels: 4_000_000,
                    max_dimension: 10_000,
                    max_compressed_bytes: png.len(),
                },
            )
            .unwrap()
        })
        .collect();
    let pad = 24usize;
    let width = decoded.iter().map(|g| g.width()).max().unwrap() + 2 * pad;
    let row_h: usize = decoded.iter().map(|g| g.height() + pad).sum();
    let height = pad + row_h * 2 + pad;
    let mut data = vec![255u8; width * height];
    let mut y_cur = pad;
    for _ in 0..2 {
        for g in &decoded {
            for y in 0..g.height() {
                let dst = (y_cur + y) * width + pad;
                data[dst..dst + g.width()].copy_from_slice(g.row(y));
            }
            y_cur += g.height() + pad;
        }
    }
    let img = ImageRef::Gray {
        width,
        height,
        data: &data,
    };

    let deu = Model::from_path("deu", model_path("deu")).unwrap();
    let eng = Model::from_path("eng", model_path("eng")).unwrap();

    let assert_same = |label: &str, a: &[evb_ocr::Line], b: &[evb_ocr::Line]| {
        assert_eq!(a.len(), b.len(), "{label}: line count mismatch");
        assert!(!a.is_empty(), "{label}: expected recognized lines");
        for (li, (la, lb)) in a.iter().zip(b).enumerate() {
            assert_eq!(la.rtl, lb.rtl, "{label} line {li}: rtl");
            assert_eq!(
                (la.bbox.left, la.bbox.top, la.bbox.right, la.bbox.bottom),
                (lb.bbox.left, lb.bbox.top, lb.bbox.right, lb.bbox.bottom),
                "{label} line {li}: bbox"
            );
            assert_eq!(la.baseline, lb.baseline, "{label} line {li}: baseline");
            assert_eq!(
                la.words.len(),
                lb.words.len(),
                "{label} line {li}: word count"
            );
            for (wi, (wa, wb)) in la.words.iter().zip(&lb.words).enumerate() {
                assert_eq!(wa.text, wb.text, "{label} line {li} word {wi}: text");
                assert_eq!(
                    (wa.bbox.left, wa.bbox.top, wa.bbox.right, wa.bbox.bottom),
                    (wb.bbox.left, wb.bbox.top, wb.bbox.right, wb.bbox.bottom),
                    "{label} line {li} word {wi}: bbox"
                );
                assert_eq!(
                    (wa.confidence, &wa.language, wa.spaces_before, wa.direction),
                    (wb.confidence, &wb.language, wb.spaces_before, wb.direction),
                    "{label} line {li} word {wi}: metadata"
                );
            }
        }
    };

    for (label, models, quality) in [
        ("deu-balanced", vec![deu.clone()], Quality::Balanced),
        ("deu-poorscan", vec![deu.clone()], Quality::PoorScan),
        ("deu+eng-balanced", vec![deu, eng], Quality::Balanced),
    ] {
        let rec = Recognizer::new(
            models,
            Options {
                quality,
                ..Options::default()
            },
        )
        .unwrap();
        let seq = rec.recognize_borrowed_with_threads(img, 1).unwrap();
        let par = rec.recognize_borrowed_with_threads(img, 4).unwrap();
        assert_same(label, &seq, &par);
    }
}

fn page_with_side_caption(clockwise: bool) -> Image {
    let png = include_bytes!("../../scan-cleanup/tests/fixtures/rescue/line-03-long-word.png");
    let strip = decode_png_gray(
        &png[..],
        DecodeLimits {
            max_pixels: 1_000_000,
            max_dimension: 10_000,
            max_compressed_bytes: png.len(),
        },
    )
    .unwrap();
    let (width, height, span) = (1280, 1000, 650);
    let mut data = vec![255; width * height];
    for y in 0..strip.height() {
        let row = &strip.row(y)[..span];
        for i in 0..6 {
            let start = (100 + i * 75 + y) * width + 70;
            data[start..start + span].copy_from_slice(row);
        }
        for (x, &sample) in row.iter().enumerate() {
            let (dx, dy) = if clockwise {
                (strip.height() - 1 - y, x)
            } else {
                (y, span - 1 - x)
            };
            data[(130 + dy) * width + 1060 + dx] = sample;
        }
    }
    Image::Gray {
        width,
        height,
        data,
    }
}

#[test]
fn side_caption_character_boxes_stay_inside_their_words() {
    let engine = Recognizer::new(
        vec![Model::from_path("eng", model_path("eng")).unwrap()],
        Options {
            characters: true,
            dpi: 200,
            ..Options::default()
        },
    )
    .unwrap();
    let lines = engine.recognize(page_with_side_caption(false)).unwrap();
    assert!(lines
        .iter()
        .any(|l| l.kind != evb_ocr::BlockKind::VerticalText && l.words[0].text == "griechische"));
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.kind == evb_ocr::BlockKind::VerticalText)
            .count(),
        1
    );
    for line in lines {
        if line.kind == evb_ocr::BlockKind::VerticalText {
            assert_eq!(line.words[0].text, "griechische");
        }
        for word in line.words {
            let b = word.bbox;
            assert!(!word.characters.is_empty());
            for c in word.characters {
                let s = c.bbox;
                assert!(
                    s.width() > 0
                        && s.height() > 0
                        && s.left >= b.left
                        && s.top >= b.top
                        && s.right <= b.right
                        && s.bottom <= b.bottom,
                    "character {:?} outside word {:?}",
                    s,
                    b
                );
            }
        }
    }
}
