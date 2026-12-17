//! Run with --features staged-models after staging the production model set.
#![cfg(feature = "staged-models")]

use evb_ocr::{Image, Model, Options, Recognizer};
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
