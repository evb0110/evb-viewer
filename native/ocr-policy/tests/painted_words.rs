use evb_ocr_policy::layer::Layer;
use serde_json::json;

#[test]
fn a_margin_mark_does_not_remove_a_word_but_printed_body_text_does() {
    let page: Layer = serde_json::from_value(json!({
        "rasterWidthPx": 900.0,
        "rasterHeightPx": 450.0,
        "blocks": [{"lines": [{
            "bbox":[53,63,466,108], "direction":"ltr", "words":[
                {"text":"Quartz","bbox":[53,63,240,108],"direction":"ltr","spaceAfter":true},
                {"text":"county","bbox":[259,63,466,108],"direction":"ltr","spaceAfter":false}
            ]
        }]}]
    }))
    .unwrap();
    let mut printed = page.clone();
    printed.filter_painted(&[[53.0 / 900.0, 63.0 / 450.0, 240.0 / 900.0, 108.0 / 450.0]]);
    assert_eq!(printed.text(), "county");
    let mut distant = page.clone();
    distant.filter_painted(&[[0.86, 0.84, 0.88, 0.86]]);
    assert_eq!(distant.text(), "Quartz county");
    let mut superscript = page;
    superscript.filter_painted(&[[232.0 / 900.0, 70.0 / 450.0, 242.0 / 900.0, 90.0 / 450.0]]);
    assert_eq!(superscript.text(), "Quartz county");
}

#[test]
fn smaller_painted_area_must_be_comparable_before_using_its_overlap_fraction() {
    let page: Layer = serde_json::from_value(json!({
        "rasterWidthPx": 128.0,
        "rasterHeightPx": 128.0,
        "blocks": [{"lines": [{
            "bbox":[32,32,96,96], "direction":"ltr", "words":[
                {"text":"Printed","bbox":[32,32,96,96],"direction":"ltr","spaceAfter":false}
            ]
        }]}]
    }))
    .unwrap();
    // Areas 448, 512, and 576 against a 4096 square-pixel word.
    // Each mark is entirely within the word, but none fills 35% of it.
    for (height, expected) in [(28., "Printed"), (32., ""), (36., "")] {
        let mut result = page.clone();
        result.filter_painted(&[[32. / 128., 32. / 128., 48. / 128., (32. + height) / 128.]]);
        assert_eq!(result.text(), expected);
    }
}
