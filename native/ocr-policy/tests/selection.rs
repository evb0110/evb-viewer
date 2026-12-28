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

#[test]
fn text_read_only_in_part_is_recognized_where_that_can_help() {
    let good = "Readable harvest notes of this year";
    let painted = json!({"paintedText": true});
    let doubt = json!({"uncertain": "a page content stream could not be parsed"});
    let hidden = json!({"hiddenText": true});
    let evb = json!({"evbOcrLayer": true, "paintedText": true});
    let some_box = json!([[0.1, 0.1, 0.2, 0.2]]);
    // Text, unreadable characters, visibility, boxes, and what each policy does.
    let cases = [
        (
            "good text",
            good,
            3,
            &painted,
            Some(&some_box),
            [false, false, true],
        ),
        (
            "damaged content",
            good,
            0,
            &doubt,
            Some(&some_box),
            [false, false, true],
        ),
        (
            "mostly lost",
            good,
            60,
            &painted,
            Some(&some_box),
            [true, true, true],
        ),
        (
            "broken words",
            "a b c",
            1,
            &painted,
            Some(&some_box),
            [true, true, true],
        ),
        (
            "no readable text",
            "",
            60,
            &painted,
            Some(&json!([])),
            [true, true, true],
        ),
        (
            "only a comma",
            ",",
            60,
            &painted,
            Some(&json!([])),
            [true, true, true],
        ),
        // Without the places of the words that stay, a word could appear twice.
        ("no places", good, 60, &painted, None, [false; 3]),
        ("no places after damage", good, 60, &doubt, None, [false; 3]),
        (
            "good hidden text",
            good,
            3,
            &hidden,
            None,
            [false, false, true],
        ),
        (
            "mostly lost hidden text",
            good,
            60,
            &hidden,
            None,
            [true, false, true],
        ),
        // A page OCR has worked on is not done again and again.
        (
            "own layer",
            good,
            60,
            &evb,
            Some(&some_box),
            [false, true, true],
        ),
    ];
    for (case, text, unreadable, visibility, boxes, expected) in cases {
        let policies = [Policy::MissingOnly, Policy::ReplaceEvb, Policy::ReplaceAll];
        for (policy, recognized) in policies.into_iter().zip(expected) {
            let input: SelectionInput = serde_json::from_value(json!({
                "pages": [{"pageNumber": 7, "languages": ["eng"]}],
                "supersessionPolicy": policy,
                "visibility": {"7": visibility},
                "texts": {"7": text},
                "unreadable": {"7": unreadable},
                "textBoxes": boxes.map_or(json!({}), |boxes| json!({"7": boxes})),
            }))
            .unwrap();
            let selection = select(input);
            assert_eq!(
                !selection.pages.is_empty(),
                recognized,
                "{case}, {policy:?}"
            );
            if !recognized && case != "own layer" {
                assert!(
                    selection.warnings[0].starts_with("Skipped page 7: "),
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn replacing_foreign_ocr_on_a_numbered_scan_keeps_the_folio_box() {
    let folio = [0.45, 0.95, 0.5, 0.98];
    for policy in [Policy::MissingOnly, Policy::ReplaceEvb, Policy::ReplaceAll] {
        let selected = select(serde_json::from_value(json!({
            "pages": [{"pageNumber": 1, "languages": ["eng"]}],
            "supersessionPolicy": policy,
            "visibility": {"1": {"paintedText": true, "hiddenText": true, "imageCoverage": 1.0}},
            "texts": {"1": "Invoice INV-204B 7"}, "textBoxes": {"1": [folio]},
        })).unwrap());
        let replace = policy == Policy::ReplaceAll;
        assert_eq!(selected.pages.len(), usize::from(replace));
        if replace {
            assert_eq!(selected.pages[0].painted_text_boxes, [folio]);
        }
    }
}

#[test]
fn a_scan_beside_typed_text_needs_the_positions_of_the_existing_words() {
    for policy in [Policy::MissingOnly, Policy::ReplaceAll] {
        let mut input: SelectionInput = serde_json::from_value(json!({
            "pages": [{"pageNumber": 1, "languages": ["eng"]}],
            "supersessionPolicy": policy,
            "visibility": {"1": {"paintedText": true, "imageCoverage": 0.5}},
            "texts": {"1": "Long typeset commentary. ".repeat(20)},
        }))
        .unwrap();
        input.visibility.get_mut(&1).unwrap().uncovered_scan = true;
        let result = select(input);
        assert!(result.pages.is_empty());
        assert!(result.warnings[0].contains("painted-text geometry probe was unavailable"));
    }
}

#[test]
fn only_newly_selected_picture_pages_need_the_stricter_reading() {
    for (text, strict) in [
        ("Typed commentary ".repeat(30), true),
        ("Caption".into(), false),
    ] {
        let mut input: SelectionInput = serde_json::from_value(json!({
            "pages": [{"pageNumber": 1, "languages": ["eng"]}],
            "supersessionPolicy": "missing-only",
            "visibility": {"1": {"paintedText": true, "imageCoverage": 0.5}},
            "texts": {"1": text},
            "textBoxes": {"1": [[0.1, 0.1, 0.6, 0.2]]}
        }))
        .unwrap();
        input.visibility.get_mut(&1).unwrap().uncovered_scan = true;
        assert_eq!(select(input).pages[0].picture_only, strict);
    }
}
