use evb_ocr_policy::selection::{select, Policy, SelectionInput};
use serde_json::json;

#[test]
fn existing_text_selection_by_policy() {
    let cases = [
        ("no text", Some(""), json!({}), [true, true, true]),
        (
            "native text",
            Some("Printed words"),
            json!({"paintedText": true}),
            [false, false, false],
        ),
        (
            "EVB OCR",
            Some("Readable words"),
            json!({"evbOcrLayer": true}),
            [false, true, true],
        ),
        (
            "damaged EVB OCR",
            Some("a b c"),
            json!({"evbOcrLayer": true}),
            [true, true, true],
        ),
        (
            "foreign OCR",
            Some("Readable words"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "damaged foreign OCR",
            Some("a b c"),
            json!({"hiddenText": true}),
            [true, false, true],
        ),
        (
            "empty foreign OCR",
            Some(""),
            json!({"hiddenText": true}),
            [true, false, true],
        ),
        (
            "foreign OCR without probe",
            None,
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "damaged EVB OCR without probe",
            None,
            json!({"evbOcrLayer": true, "hiddenText": true}),
            [true, true, true],
        ),
    ];
    let policies = [Policy::MissingOnly, Policy::ReplaceEvb, Policy::ReplaceAll];

    for (case, text, visibility, expected) in cases {
        for (policy, should_schedule) in policies.into_iter().zip(expected) {
            let mut input: SelectionInput = serde_json::from_value(json!({
                "pages": [{"pageNumber": 1, "languages": ["eng"]}],
                "supersessionPolicy": policy,
                "visibility": {"1": visibility},
                "texts": {},
            }))
            .unwrap();
            if let Some(text) = text {
                input.texts.insert(1, text.to_owned());
            }
            assert_eq!(
                !select(input).pages.is_empty(),
                should_schedule,
                "{case}, {policy:?}"
            );
        }
    }
}
