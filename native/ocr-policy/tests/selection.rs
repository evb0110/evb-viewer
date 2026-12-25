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
            [true, true, true],
        ),
        (
            "foreign OCR without probe",
            None,
            json!({"hiddenText": true}),
            [true, false, true],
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

#[test]
fn missing_only_preserves_alphanumeric_identifiers_and_replaces_unreadable_text() {
    let cases = [
        // Correct foreign alphanumeric identifiers stay under missing-only and replace-evb.
        (
            "foreign identifier B0I15S8",
            Some("B0I15S8"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "foreign identifier R0I18",
            Some("R0I18"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "foreign identifier AB12345",
            Some("AB12345"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        // Correct EVB alphanumeric identifiers stay under missing-only (running twice writes nothing).
        (
            "EVB identifier B0I15S8",
            Some("B0I15S8"),
            json!({"evbOcrLayer": true}),
            [false, true, true],
        ),
        (
            "EVB identifier BOI15S8",
            Some("BOI15S8"),
            json!({"evbOcrLayer": true}),
            [false, true, true],
        ),
        (
            "EVB identifier AB12",
            Some("AB12"),
            json!({"evbOcrLayer": true}),
            [false, true, true],
        ),
        // Digits-only and ordinary prose stay under missing-only.
        (
            "foreign digits only",
            Some("123456"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "EVB digits only",
            Some("123456"),
            json!({"evbOcrLayer": true}),
            [false, true, true],
        ),
        (
            "foreign ordinary prose",
            Some("Archive"),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        (
            "foreign table of single digits",
            Some("1 7 3\n4 0 9 -\n2 8 5 ."),
            json!({"hiddenText": true}),
            [false, false, true],
        ),
        // One readable digit does not make a broken layer readable.
        (
            "foreign rubbish with a digit",
            Some(".,;: 7 --- ... ~~ *"),
            json!({"hiddenText": true}),
            [true, false, true],
        ),
        // Undecodable, empty, or fragmented text is still replaced under missing-only.
        (
            "undecodable foreign hidden text",
            None,
            json!({"hiddenText": true}),
            [true, false, true],
        ),
        (
            "single stray letter",
            Some("A"),
            json!({"hiddenText": true}),
            [true, false, true],
        ),
        (
            "fragmented broken OCR",
            Some("a b c"),
            json!({"hiddenText": true}),
            [true, false, true],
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
