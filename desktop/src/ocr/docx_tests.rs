use super::*;
use flate2::read::DeflateDecoder;
use serde_json::Value;
use std::io::Read;

/// The named entries of a ZIP, read through its central directory, with their CRC checked.
pub fn unzip(bytes: &[u8]) -> Vec<(String, String)> {
    let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let mut end = bytes.len() - 22;
    while u32_at(end) != 0x0605_4b50 {
        end -= 1;
    }
    let count = u16_at(end + 10);
    let mut at = u32_at(end + 16);
    let mut entries = Vec::new();
    for _ in 0..count {
        assert_eq!(u32_at(at), 0x0201_4b50);
        let method = u16_at(at + 10);
        let crc = u32_at(at + 16) as u32;
        let compressed = u32_at(at + 20);
        let size = u32_at(at + 24);
        let name_len = u16_at(at + 28);
        let offset = u32_at(at + 42);
        let name = String::from_utf8(bytes[at + 46..at + 46 + name_len].to_vec()).unwrap();
        let local = offset + 30 + u16_at(offset + 26) + u16_at(offset + 28);
        let data = &bytes[local..local + compressed];
        let mut text = Vec::new();
        if method == 8 {
            DeflateDecoder::new(data).read_to_end(&mut text).unwrap();
        } else {
            text = data.to_vec();
        }
        assert_eq!(text.len(), size, "{name}");
        let mut check = Crc::new();
        check.update(&text);
        assert_eq!(check.sum(), crc, "{name}");
        entries.push((name, String::from_utf8(text).unwrap()));
        at += 46 + name_len + u16_at(at + 30) + u16_at(at + 32);
    }
    entries
}

fn page(value: &Value) -> DocxPage {
    let mut directions = Directions::new();
    for entry in value["directions"].as_array().into_iter().flatten() {
        let (r, c, p) = (
            entry[0].as_u64().unwrap() as usize,
            entry[1].as_u64().unwrap() as usize,
            entry[2].as_u64().unwrap() as usize,
        );
        directions
            .entry((r, c))
            .or_default()
            .insert(p, entry[3].as_bool().unwrap());
    }
    DocxPage {
        text: value["text"].as_str().unwrap().to_owned(),
        layout: serde_json::from_value(value["layout"].clone()).ok(),
        number: value["pageNumber"].as_u64().map(|n| n as u32),
        directions,
    }
}

/// Every case `desktop/scripts/export-docx.mjs` recorded from the TypeScript writer.
#[test]
fn writes_the_document_the_typescript_writer_writes() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../tests/fixtures/docx-document.json")).unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let pages: Vec<io::Result<DocxPage>> = case["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| Ok(page(p)))
            .collect();
        let mut bytes = Vec::new();
        write(&mut bytes, pages, false, &|| false).unwrap();
        let entries = unzip(&bytes);
        let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
        let expected: Vec<&str> = case["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        assert_eq!(names, expected, "{}", case["name"]);
        let document = &entries
            .iter()
            .find(|(n, _)| n == "word/document.xml")
            .unwrap()
            .1;
        assert_eq!(
            document,
            case["documentXml"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn a_stop_ends_the_write() {
    let pages = vec![Ok(DocxPage {
        text: "one".into(),
        ..Default::default()
    })];
    let error = write(Vec::new(), pages, false, &|| true).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn structured_table_keeps_physical_columns_and_cell_directions() {
    for direction in ["rtl", "ltr"] {
        let table = page(&serde_json::json!({
            "text":"", "layout":{"regions":[{"direction":direction,"kind":"table","columns":[],
            "table":{"rows":1,"cols":3,"cells":[
                {"row":0,"col":2,"paragraphs":["Right"]},
                {"row":0,"col":0,"colSpan":2,"paragraphs":["שמאל"]}]}}]}
        }));
        let mut output = DocumentXml::new(false);
        let xml = output.page(&table);
        assert!(xml.contains("<w:gridSpan w:val=\"2\"/>"));
        assert!(xml.find(">שמאל<").unwrap() < xml.find(">Right<").unwrap());
        assert!(xml.contains("<w:bidi/>"));
        assert!(
            !xml.contains("<w:bidiVisual/>"),
            "physical columns must not mirror"
        );
    }
}

#[test]
fn a_suppressed_divider_breaks_the_paragraph_continuation() {
    let region = |number, text, kind| {
        page(&serde_json::json!({
            "text":text, "pageNumber":number, "layout":{"regions":[
                {"direction":"ltr","columns":[[text]],"kind":kind}
            ]}
        }))
    };
    let first = region(1, "The first independent entry remains open", "prose");
    let second = region(2, "iv", "footer");
    let next = |number| region(number, "another independent entry.", "prose");
    let write_pages = |pages: &[DocxPage]| {
        let mut xml = DocumentXml::new(false);
        let mut body: String = pages.iter().map(|p| xml.page(p)).collect();
        body.push_str(&xml.end());
        body
    };
    let joined = write_pages(&[first.clone(), next(2)]);
    assert!(joined.contains("open another independent"));
    let separated = write_pages(&[first.clone(), next(3)]);
    assert!(separated.contains(PAGE_BREAK));
    assert_eq!(write_pages(&[first, second, next(3)]), separated);
}

#[test]
fn strong_letters_set_export_direction_independently_of_the_selected_language() {
    let direction = |text: &str, fallback: bool| {
        let mut xml = DocumentXml::new(fallback);
        xml.page(&DocxPage {
            text: text.into(),
            ..Default::default()
        })
    };
    let armenian = "Հայերեն օրինակ.";
    let auto = direction(armenian, true);
    assert_eq!(auto, direction(armenian, false));
    assert!(!auto.contains("<w:bidi/>"));
    let mixed = direction("שלום Հայերեն שלום", true);
    assert!(mixed.contains("<w:bidi/>"));
    assert!(mixed.contains("<w:r><w:t xml:space=\"preserve\">Հայերեն</w:t>"));
    assert_eq!(
        direction("English text.", true),
        direction("English text.", false)
    );
}

#[test]
fn unique_numbered_headers_and_roman_lookalikes_survive_export() {
    let mut body = DocumentXml::new(false);
    let mut xml = String::new();
    for (i, header) in [
        "Chapter 1",
        "Chapter 2",
        "CIVIL",
        "xiv",
        "ISBN 12-3",
        "ISBN 1-23",
        "Appendix notes",
        "Appendix notes",
    ]
    .iter()
    .enumerate()
    {
        xml.push_str(&body.page(&page(&serde_json::json!({
            "text":"", "pageNumber":i + 1, "layout":{"regions":[
                {"columns":[[header]],"direction":"ltr","kind":"header"},
                {"columns":[["Independent body."]],"direction":"ltr","kind":"prose"}
            ]}
        }))));
    }
    xml.push_str(&body.end());
    for header in [
        "Chapter 1",
        "Chapter 2",
        "CIVIL",
        "ISBN 12-3",
        "ISBN 1-23",
        "Appendix notes",
    ] {
        assert_eq!(xml.matches(header).count(), 1, "{header}");
    }
    assert!(!xml.contains(">xiv<"));
}

#[test]
fn a_numbered_running_title_does_not_consume_a_header_slot_per_page() {
    let mut body = DocumentXml::new(false);
    let mut xml = String::new();
    for number in 1..=70 {
        xml.push_str(&body.page(&page(&serde_json::json!({
            "text":"", "pageNumber":number,"layout":{"regions":[
                {"columns":[[format!("Running title {number}")]],"direction":"ltr","kind":"header"},
                {"columns":[["another part of the same sentence"]],"direction":"ltr","kind":"prose"}
            ]}
        }))));
    }
    xml.push_str(&body.end());
    assert_eq!(xml.matches("Running title").count(), 1);
}

#[test]
fn changing_numbered_headers_use_only_the_previous_source_page() {
    let export = |pages: &[(u32, &str, &str, &str)]| {
        let mut body = DocumentXml::new(false);
        let mut xml = String::new();
        for &(number, title, kind, prose) in pages {
            xml.push_str(&body.page(&page(&serde_json::json!({
                "text":"", "pageNumber":number, "layout":{"regions":[
                    {"columns":[[title]],"direction":"ltr","kind":kind},
                    {"columns":[[prose]],"direction":"ltr","kind":"prose"}
                ]}
            }))));
        }
        xml.push_str(&body.end());
        xml
    };
    assert!(
        export(&[
            (1, "Annex 5", "header", "A complete clause."),
            (5, "Interim", "header", "A long continuing clause"),
            (6, "Annex 6", "header", "and the clause ends."),
        ])
        .contains(">Annex 6<")
    );
    assert_eq!(
        export(&[
            (1, "Book 1", "header", "A long continuing clause"),
            (2, "Book 2", "header", "and the clause ends."),
            (3, "Book 1", "header", "Separate."),
        ])
        .matches(">Book 1<")
        .count(),
        1
    );
    assert!(
        export(&[
            (1, "Book 1", "footer", "A long continuing clause"),
            (2, "Book 2", "header", "and the clause ends."),
        ])
        .contains(">Book 2<")
    );
    assert!(
        export(&[
            (1, "Book 1", "header", "A long continuing clause"),
            (3, "Book 3", "header", "and the clause ends."),
        ])
        .contains(">Book 3<")
    );
}

#[test]
fn printed_folios_follow_the_book_not_the_pdf_or_sentence() {
    let mut body = DocumentXml::new(false);
    let pages = [
        (1, "24 Book title", "One complete sentence."),
        (2, "Other title 25", "A second complete sentence."),
        (3, "26 Book title", "A third complete sentence."),
        (4, "Other title 27", "A fourth complete sentence."),
        (5, "Book title 28", "A fifth complete sentence."),
        (6, "Other title 34", "A different numbered title."),
        (7, "ISBN 12-3", "A fresh sentence."),
        (8, "ISBN 1-23", "Another sentence."),
        (9, "CIVIL", "A final sentence."),
    ];
    let mut xml = String::new();
    for (number, title, prose) in pages {
        xml.push_str(&body.page(&page(&serde_json::json!({
            "text":"", "pageNumber":number, "layout":{"regions":[
                {"columns":[[title]],"direction":"ltr","kind":"header"},
                {"columns":[[prose]],"direction":"ltr","kind":"prose"}
            ]}
        }))));
    }
    xml.push_str(&body.end());
    for kept in [
        "24 Book title",
        "Other title 25",
        "Other title 34",
        "ISBN 12-3",
        "ISBN 1-23",
        "CIVIL",
    ] {
        assert!(xml.contains(kept), "{kept}");
    }
    for removed in ["26 Book title", "Other title 27", "Book title 28"] {
        assert!(!xml.contains(removed), "{removed}");
    }
}

#[test]
fn a_moving_printed_folio_does_not_interrupt_an_open_paragraph() {
    let mut body = DocumentXml::new(false);
    let first = page(
        &serde_json::json!({"text":"","pageNumber":7,"layout":{"regions":[
            {"columns":[["Reference book 25"]],"direction":"ltr","kind":"header"},
            {"columns":[["A complete paragraph remains"]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let next = page(
        &serde_json::json!({"text":"","pageNumber":8,"layout":{"regions":[
            {"columns":[["26 Reference book"]],"direction":"ltr","kind":"header"},
            {"columns":[["open at the next page."]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let mut xml = body.page(&first);
    xml.push_str(&body.page(&next));
    xml.push_str(&body.end());
    assert!(xml.contains("remains open at the next page."));
    assert!(!xml.contains("26 Reference book"));
}

#[test]
fn ambiguous_short_numbered_titles_do_not_disappear() {
    for titles in [
        ["Chapter 10", "Chapter 11", "Chapter 12"],
        ["10 Chapter", "11 Chapter", "12 Chapter"],
        ["Chapter 1", "Chapter 2", "Chapter 3"],
        ["Annex 10", "Other matter", "Annex 12"],
        ["Abschnitt 10", "Abschnitt 11", "Abschnitt 12"],
        ["الفصل 10", "الفصل 11", "الفصل 12"],
    ] {
        let mut writer = DocumentXml::new(false);
        let mut xml = String::new();
        for (i, title) in titles.iter().enumerate() {
            xml.push_str(&writer.page(&page(&serde_json::json!({
                "text":"", "pageNumber":i + 1, "layout":{"regions":[
                    {"columns":[[title]],"direction":"ltr","kind":"header"},
                    {"columns":[["An independent complete sentence."]],"direction":"ltr","kind":"prose"}
                ]}
            }))));
        }
        xml.push_str(&writer.end());
        // A bidi run may divide the Arabic title. All its independently
        // numbered paragraphs must survive, not just the first.
        for title in titles {
            let letter = title
                .split_whitespace()
                .find(|s| s.chars().any(layout::is_letter_char))
                .unwrap();
            if title.starts_with("الفصل") {
                assert_eq!(xml.matches(letter).count(), 3);
            } else {
                assert!(xml.contains(title), "{title}");
            }
        }
    }
}

#[test]
fn t476_p1_docx_cross_page_hyphen_evidence_digits_and_names() {
    let mut writer = DocumentXml::new(false);
    let p1 = page(
        &serde_json::json!({"text":"","pageNumber":1,"layout":{"regions":[
            {"columns":[["A well-known rule ends well-"]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let p2 = page(
        &serde_json::json!({"text":"","pageNumber":2,"layout":{"regions":[
            {"columns":[["known, and Rimsky-"]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let p3 = page(
        &serde_json::json!({"text":"","pageNumber":3,"layout":{"regions":[
            {"columns":[["Korsakov lived 1844-"]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let p4 = page(
        &serde_json::json!({"text":"","pageNumber":4,"layout":{"regions":[
            {"columns":[["1908."]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let mut xml = writer.page(&p1);
    xml.push_str(&writer.page(&p2));
    xml.push_str(&writer.page(&p3));
    xml.push_str(&writer.page(&p4));
    xml.push_str(&writer.end());
    assert!(
        xml.contains("ends well-known, and Rimsky-Korsakov lived 1844-1908."),
        "got xml: {xml}"
    );

    // An unreadable/skipped page between two pages must never join a hyphen across the gap.
    let mut writer = DocumentXml::new(false);
    let g1 = page(
        &serde_json::json!({"text":"","pageNumber":1,"layout":{"regions":[
            {"columns":[["Split across a gap hy-"]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let g3 = page(
        &serde_json::json!({"text":"","pageNumber":3,"layout":{"regions":[
            {"columns":[["phenated."]],"direction":"ltr","kind":"prose"}
        ]}}),
    );
    let mut gap_xml = writer.page(&g1);
    gap_xml.push_str(&writer.page(&g3));
    gap_xml.push_str(&writer.end());
    assert!(
        gap_xml.contains("hy-</w:t>") && gap_xml.contains(">phenated.<"),
        "must not join across missing page 2: {gap_xml}"
    );
}
