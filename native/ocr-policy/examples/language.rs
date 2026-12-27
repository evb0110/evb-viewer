//! Compare every corpus reading with the reference scorer over JSON lines.
use evb_ocr_policy::{language::identify, Script};
use serde::Deserialize;
use std::io::{self, BufRead};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Trial {
    text: String,
    script: Script,
    exact: bool,
    code: String,
    early_print: bool,
    plausible: bool,
    confidence: f64,
    likelihood: f64,
    margin: f64,
}

fn main() {
    let mut count = 0;
    for line in io::stdin().lock().lines() {
        let expected: Trial = serde_json::from_str(&line.unwrap()).unwrap();
        let actual = identify(&expected.text, expected.script, expected.exact);
        count += 1;
        assert_eq!(actual.code, expected.code, "trial {count}");
        assert_eq!(actual.early_print, expected.early_print, "trial {count}");
        assert_eq!(actual.plausible, expected.plausible, "trial {count}");
        for (a, b) in [
            (actual.confidence, expected.confidence),
            (actual.likelihood, expected.likelihood),
            (actual.margin, expected.margin),
        ] {
            assert!((a - b).abs() < 1e-10, "trial {count}: {a} != {b}");
        }
    }
    assert!(count > 0);
    println!("{count} matching language readings");
}
