use super::requests::{self, Op, Reply};
use lopdf::{dictionary, Document, Object, Stream};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MODIFIED_AT: &str = "D:20261202000000Z";
const RESTRICTED_FLAGS: [(i64, &str); 5] = [
    (2, "hidden"),
    (32, "noview"),
    (64, "readonly"),
    (128, "locked"),
    (512, "lockedcontents"),
];

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ws03")
        .join(name)
}

fn temp_path(label: &str, extension: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-pdf-page-ops-ws03-{label}-{}-{nonce}-{seq}.{extension}",
        std::process::id()
    ))
}

struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn parse_annotations(input: &Path) -> Vec<Value> {
    let output = temp_path("parse", "jsonl");
    let _cleanup = Cleanup(vec![output.clone()]);
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input],
        Some(&output),
        0,
        &[],
        MODIFIED_AT.as_bytes(),
    );
    assert!(
        result.is_ok(),
        "parse-annotations failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    let text = fs::read_to_string(&output).unwrap();
    let mut entries = Vec::new();
    for line in text.lines().skip(1) {
        let chunk: Value = serde_json::from_str(line).unwrap();
        if let Some(items) = chunk["entries"].as_array() {
            entries.extend(items.iter().cloned());
        }
    }
    entries
}

fn run_save_mutations(input: &Path, output: &Path, payload: &Value, _append: bool) -> Reply {
    let mutations = temp_path("mutations", "json");
    let _cleanup = Cleanup(vec![mutations.clone()]);
    fs::write(&mutations, serde_json::to_vec(payload).unwrap()).unwrap();
    requests::mutations(input, output, &mutations, MODIFIED_AT, None)
}

fn run_conformance(input: &Path) -> Reply {
    requests::run(Op::Conformance, &[input], None, 0, &[], b"")
}

fn run_extract_pages(input: &Path, output: &Path, pages: &str) -> Reply {
    let pages_file = temp_path("extract-pages", "txt");
    let _cleanup = Cleanup(vec![pages_file.clone()]);
    fs::write(&pages_file, pages).unwrap();
    requests::run(
        Op::ExtractPages,
        &[input],
        Some(output),
        0,
        &requests::pages(&pages_file),
        b"",
    )
}

fn run_split_pages(input: &Path, output: &Path, instructions: &Value) -> Reply {
    let instructions_file = temp_path("split-instructions", "json");
    let _cleanup = Cleanup(vec![instructions_file.clone()]);
    fs::write(
        &instructions_file,
        serde_json::to_vec(instructions).unwrap(),
    )
    .unwrap();
    requests::run(
        Op::SplitPagesFile,
        &[input],
        Some(output),
        0,
        &[],
        &requests::payload(&instructions_file),
    )
}

fn rect(x1: f64, y1: f64, x2: f64, y2: f64) -> Object {
    Object::Array(vec![
        Object::Real(x1 as f32),
        Object::Real(y1 as f32),
        Object::Real(x2 as f32),
        Object::Real(y2 as f32),
    ])
}

#[test]
fn l52_flags_fixture_shows_locked_notes_read_only_and_refuses_mutations() {
    let fixture = fixture_path("flags.pdf");
    let original_bytes = fs::read(&fixture).unwrap();
    let entries = parse_annotations(&fixture);
    assert_eq!(entries.len(), 9);

    for (expected_name, expected_kind, read_only) in [
        ("invisible", "note", false),
        ("hidden", "foreign", false),
        ("print", "note", false),
        ("nozoom", "note", false),
        ("norotate", "note", false),
        ("noview", "foreign", false),
        ("readonly", "note", true),
        ("locked", "note", true),
        ("lockedcontents", "note", true),
    ] {
        let entry = entries
            .iter()
            .find(|item| item["name"] == expected_name)
            .unwrap_or_else(|| panic!("missing entry {expected_name}"));
        assert_eq!(entry["kind"], expected_kind, "entry {expected_name}");
        assert_eq!(
            entry["readOnly"] == true,
            read_only,
            "entry {expected_name}"
        );
    }

    let work = temp_path("flags-work", "pdf");
    let _cleanup = Cleanup(vec![work.clone()]);
    for &(flag, name) in &RESTRICTED_FLAGS {
        let entry = entries.iter().find(|item| item["name"] == name).unwrap();
        let object_number = entry["objectNumber"].as_u64().unwrap();
        let generation_number = entry["generationNumber"].as_u64().unwrap();

        let payloads = [
            (
                "direct-edit",
                json!({"updates": [{"objectNumber": object_number, "generationNumber": generation_number, "text": "tampered"}]}),
            ),
            (
                "direct-move",
                json!({"geometryUpdates": [{"objectNumber": object_number, "generationNumber": generation_number, "pageIndex": 0, "markerRect": {"left": 0.2, "top": 0.2, "width": 0.08, "height": 0.08}}]}),
            ),
            (
                "stable-upsert",
                json!({"notes": [{"pageIndex": 0, "stableKey": name, "text": "tampered", "markerRect": {"left": 0.2, "top": 0.2, "width": 0.08, "height": 0.08}}]}),
            ),
            (
                "direct-delete",
                json!({"deletes": [{"pageIndex": 0, "objectNumber": object_number, "generationNumber": generation_number}]}),
            ),
            (
                "stable-delete",
                json!({"deletes": [{"pageIndex": 0, "stableKey": name}]}),
            ),
        ];

        for (label, payload) in payloads {
            for append in [true, false] {
                fs::write(&work, &original_bytes).unwrap();
                let result = run_save_mutations(&work, &work, &payload, append);
                assert!(
                    !result.is_ok(),
                    "expected refusal for {name} (F={flag}) {label} append={append}"
                );
                assert_eq!(
                    fs::read(&work).unwrap(),
                    original_bytes,
                    "bytes changed for {name} (F={flag}) {label} append={append}"
                );
            }
        }
    }
}

#[test]
fn l52_refuses_popup_alias_legacy_conversion_freetext_and_foreign_targets_for_all_five_flags() {
    let work = temp_path("restricted-matrix", "pdf");
    let _cleanup = Cleanup(vec![work.clone()]);

    for &(flag, flag_name) in &RESTRICTED_FLAGS {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let blank_ap = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect(0.0, 0.0, 0.0, 0.0),
            },
            Vec::new(),
        ));

        let note_id = document.new_object_id();
        let note_popup_id = document.new_object_id();
        document.set_object(
            note_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(20.0, 20.0, 40.0, 40.0),
                "NM" => Object::string_literal("restricted-note"),
                "Contents" => Object::string_literal("original note"),
                "F" => flag,
                "Popup" => note_popup_id,
                "P" => page_id,
            },
        );
        document.set_object(
            note_popup_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Parent" => note_id,
                "Rect" => rect(20.0, 20.0, 40.0, 40.0),
                "F" => 28,
                "P" => page_id,
            },
        );

        let legacy_id = document.new_object_id();
        let legacy_popup_id = document.new_object_id();
        document.set_object(
            legacy_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                "NM" => Object::string_literal("restricted-legacy"),
                "Contents" => Object::string_literal("legacy marker"),
                "F" => flag,
                "Popup" => legacy_popup_id,
                "AP" => dictionary! {"N" => blank_ap},
                "P" => page_id,
            },
        );
        document.set_object(
            legacy_popup_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Parent" => legacy_id,
                "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                "F" => 28,
                "P" => page_id,
            },
        );

        let textbox_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => rect(50.0, 20.0, 150.0, 60.0),
            "NM" => Object::string_literal("restricted-box"),
            "Contents" => Object::string_literal("locked box"),
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
            "F" => flag,
            "P" => page_id,
        });

        let stamp_jpeg: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 0x01, 0x11,
            0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
        ];
        let stamp_image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "Filter" => "DCTDecode",
            },
            stamp_jpeg,
        ));
        let stamp_ap_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect(0.0, 0.0, 40.0, 20.0),
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im1" => stamp_image_id },
                },
            },
            b"q\n40 0 0 20 0 0 cm\n/Im1 Do\nQ\n".to_vec(),
        ));
        let stamp_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => rect(100.0, 65.0, 140.0, 85.0),
            "NM" => Object::string_literal("restricted-stamp"),
            "AP" => dictionary! { "N" => stamp_ap_id },
            "F" => flag,
            "P" => page_id,
        });

        let widget_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Rect" => rect(10.0, 50.0, 40.0, 70.0),
            "P" => page_id,
        });

        document.set_object(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
                "Annots" => vec![
                    Object::Reference(note_id),
                    Object::Reference(note_popup_id),
                    Object::Reference(legacy_id),
                    Object::Reference(legacy_popup_id),
                    Object::Reference(textbox_id),
                    Object::Reference(stamp_id),
                    Object::Reference(widget_id),
                ],
            },
        );
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let root_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", root_id);
        document.save(&work).unwrap();
        let original_bytes = fs::read(&work).unwrap();

        let entries = parse_annotations(&work);
        assert!(
            entries
                .iter()
                .all(|entry| entry["kind"] == "foreign" || entry["readOnly"] == true),
            "nothing may parse as editable for F={flag} ({flag_name}): {entries:?}"
        );

        let payloads = [
            (
                "popup-alias-edit",
                json!({"updates": [{"objectNumber": note_popup_id.0, "generationNumber": note_popup_id.1, "text": "tampered"}]}),
            ),
            (
                "popup-alias-move",
                json!({"geometryUpdates": [{"objectNumber": note_popup_id.0, "generationNumber": note_popup_id.1, "pageIndex": 0, "markerRect": {"left": 0.3, "top": 0.3, "width": 0.1, "height": 0.1}}]}),
            ),
            (
                "popup-alias-delete",
                json!({"deletes": [{"pageIndex": 0, "objectNumber": note_popup_id.0, "generationNumber": note_popup_id.1}]}),
            ),
            (
                "legacy-edit-conversion",
                json!({"updates": [{"objectNumber": legacy_id.0, "generationNumber": legacy_id.1, "text": "converted"}]}),
            ),
            (
                "legacy-popup-conversion",
                json!({"updates": [{"objectNumber": legacy_popup_id.0, "generationNumber": legacy_popup_id.1, "text": "converted"}]}),
            ),
            (
                "legacy-move-conversion",
                json!({"geometryUpdates": [{"objectNumber": legacy_id.0, "generationNumber": legacy_id.1, "pageIndex": 0, "markerRect": {"left": 0.4, "top": 0.4, "width": 0.01, "height": 0.01}}]}),
            ),
            (
                "legacy-upsert-conversion",
                json!({"notes": [{"pageIndex": 0, "stableKey": "restricted-legacy", "text": "converted", "markerRect": {"left": 0.4, "top": 0.4, "width": 0.01, "height": 0.01}}]}),
            ),
            (
                "textbox-direct-edit",
                json!({"textBoxes": [{"pageIndex": 0, "stableKey": "restricted-box", "annotationId": format!("{}R", textbox_id.0), "text": "tampered", "rect": [50.0, 20.0, 150.0, 60.0], "rotation": 0, "fontSize": 12.0, "color": [0, 0, 0]}]}),
            ),
            (
                "textbox-stable-edit",
                json!({"textBoxes": [{"pageIndex": 0, "stableKey": "restricted-box", "text": "tampered", "rect": [50.0, 20.0, 150.0, 60.0], "rotation": 0, "fontSize": 12.0, "color": [0, 0, 0]}]}),
            ),
            (
                "textbox-delete",
                json!({"deletes": [{"pageIndex": 0, "objectNumber": textbox_id.0, "generationNumber": textbox_id.1}]}),
            ),
            (
                "stamp-delete",
                json!({"deletes": [{"pageIndex": 0, "objectNumber": stamp_id.0, "generationNumber": stamp_id.1}]}),
            ),
            (
                "foreign-widget-edit",
                json!({"updates": [{"objectNumber": widget_id.0, "generationNumber": widget_id.1, "text": "tampered"}]}),
            ),
            (
                "foreign-widget-move",
                json!({"geometryUpdates": [{"objectNumber": widget_id.0, "generationNumber": widget_id.1, "pageIndex": 0, "markerRect": {"left": 0.3, "top": 0.3, "width": 0.1, "height": 0.1}}]}),
            ),
            (
                "foreign-widget-delete",
                json!({"deletes": [{"pageIndex": 0, "objectNumber": widget_id.0, "generationNumber": widget_id.1}]}),
            ),
        ];

        for (label, payload) in payloads {
            for append in [true, false] {
                fs::write(&work, &original_bytes).unwrap();
                let result = run_save_mutations(&work, &work, &payload, append);
                assert!(
                    !result.is_ok(),
                    "expected refusal for {label} F={flag} ({flag_name}) append={append}"
                );
                let after_bytes = fs::read(&work).unwrap();
                assert_eq!(
                    after_bytes, original_bytes,
                    "file bytes changed for {label} F={flag} ({flag_name}) append={append}"
                );
            }
        }

        // Verify /F on all restricted targets remained untouched in the saved PDF.
        let reloaded = Document::load(&work).unwrap();
        for id in [note_id, legacy_id, textbox_id, stamp_id] {
            assert_eq!(
                reloaded
                    .get_dictionary(id)
                    .unwrap()
                    .get(b"F")
                    .unwrap()
                    .as_i64()
                    .unwrap(),
                flag
            );
        }
    }
}

#[test]
fn l55_null_and_dangling_optionals_keep_notes_while_wrong_types_demote() {
    let null_reply = parse_annotations(&fixture_path("null-reply.pdf"));
    assert_eq!(null_reply.len(), 1);
    assert_eq!(null_reply[0]["kind"], "note");
    assert_ne!(null_reply[0]["readOnly"], true);
    assert_eq!(null_reply[0]["contents"], "Ordinary note");

    let null_optionals = parse_annotations(&fixture_path("null-optionals.pdf"));
    assert_eq!(null_optionals.len(), 1);
    assert_eq!(null_optionals[0]["kind"], "note");
    assert_ne!(null_optionals[0]["readOnly"], true);
    assert_eq!(
        null_optionals[0]["contents"],
        "note with null optional entries"
    );
    assert!(null_optionals[0]["author"].is_null());
    assert_eq!(null_optionals[0]["open"], false);

    let indirect_strings = parse_annotations(&fixture_path("indirect-strings.pdf"));
    assert_eq!(indirect_strings.len(), 1);
    assert_eq!(indirect_strings[0]["kind"], "note");
    assert_eq!(indirect_strings[0]["contents"], "Indirect contents");
    assert_eq!(indirect_strings[0]["author"], "Indirect author");

    // Dangling optional references stay absent, while a wrong non-null type still demotes.
    let synthetic = temp_path("l55-controls", "pdf");
    let _cleanup = Cleanup(vec![synthetic.clone()]);
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let dangling_note = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => rect(10.0, 10.0, 30.0, 30.0),
        "NM" => Object::string_literal("dangling-optionals"),
        "Contents" => Object::string_literal("dangling survives"),
        "T" => Object::Reference((999_991, 0)),
        "Open" => Object::Reference((999_992, 0)),
        "IRT" => Object::Reference((999_993, 0)),
        "F" => Object::Reference((999_994, 0)),
        "P" => page_id,
    });
    let wrong_open_note = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => rect(40.0, 10.0, 60.0, 30.0),
        "NM" => Object::string_literal("wrong-open-type"),
        "Contents" => Object::string_literal("wrong open"),
        "Open" => Object::Integer(1),
        "P" => page_id,
    });
    let wrong_author_note = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => rect(70.0, 10.0, 90.0, 30.0),
        "NM" => Object::string_literal("wrong-author-type"),
        "Contents" => Object::string_literal("wrong author"),
        "T" => Object::Integer(42),
        "P" => page_id,
    });
    document.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
            "Annots" => vec![
                Object::Reference(dangling_note),
                Object::Reference(wrong_open_note),
                Object::Reference(wrong_author_note),
            ],
        },
    );
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let root_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", root_id);
    document.save(&synthetic).unwrap();

    let entries = parse_annotations(&synthetic);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["kind"], "note");
    assert_ne!(entries[0]["readOnly"], true);
    assert_eq!(entries[0]["name"], "dangling-optionals");
    assert_eq!(entries[0]["contents"], "dangling survives");
    assert!(entries[0]["author"].is_null());
    assert_eq!(entries[0]["open"], false);

    assert_eq!(entries[1]["kind"], "foreign");
    assert_eq!(entries[1]["name"], "wrong-open-type");
    assert!(entries[1]["reason"].as_str().unwrap().contains("/Open"));

    assert_eq!(entries[2]["kind"], "foreign");
    assert_eq!(entries[2]["name"], "wrong-author-type");
    assert_eq!(entries[2]["reason"], "/T must be a PDF string");

    let edited = temp_path("l55-edited", "pdf");
    let _edited = Cleanup(vec![edited.clone()]);
    let payload = json!({"updates": [{
        "objectNumber": entries[0]["objectNumber"],
        "generationNumber": entries[0]["generationNumber"],
        "text": "Edited note"
    }]});
    let saved = run_save_mutations(&synthetic, &edited, &payload, true);
    assert!(saved.is_ok(), "{}", String::from_utf8_lossy(&saved.error));
    let reopened = parse_annotations(&edited);
    assert_eq!(reopened[0]["kind"], "note");
    assert_eq!(reopened[0]["contents"], "Edited note");
}

#[test]
fn l37_null_and_dangling_co_succeed_without_co_while_wrong_type_fails() {
    let fixture = fixture_path("form-bad-co.pdf");
    let extracted = temp_path("form-bad-co-extract", "pdf");
    let split = temp_path("form-bad-co-split", "pdf");
    let dangling_input = temp_path("form-dangling-co", "pdf");
    let dangling_extract = temp_path("form-dangling-co-extract", "pdf");
    let dangling_split = temp_path("form-dangling-co-split", "pdf");
    let wrong_co_input = temp_path("form-wrong-co", "pdf");
    let wrong_co_extract = temp_path("form-wrong-co-extract", "pdf");
    let wrong_co_split = temp_path("form-wrong-co-split", "pdf");
    let malformed_elem_input = temp_path("form-malformed-co-elem", "pdf");
    let malformed_elem_extract = temp_path("form-malformed-co-elem-extract", "pdf");
    let _cleanup = Cleanup(vec![
        extracted.clone(),
        split.clone(),
        dangling_input.clone(),
        dangling_extract.clone(),
        dangling_split.clone(),
        wrong_co_input.clone(),
        wrong_co_extract.clone(),
        wrong_co_split.clone(),
        malformed_elem_input.clone(),
        malformed_elem_extract.clone(),
    ]);

    let split_instructions = json!({
        "pages": [{
            "sourcePageIndex": 0,
            "rotationQuarterTurns": 0,
            "outputs": [{
                "cropRect": {"x": 0.0, "y": 0.0, "width": 200.0, "height": 120.0}
            }]
        }]
    });

    // 1. Real Track 2 fixture with /CO null
    let extract_out = run_extract_pages(&fixture, &extracted, "1");
    assert!(
        extract_out.is_ok(),
        "extract-pages failed on form-bad-co.pdf: {}",
        String::from_utf8_lossy(&extract_out.error)
    );
    let extracted_doc = Document::load(&extracted).unwrap();
    let extracted_form = extracted_doc
        .dereference(extracted_doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(!extracted_form.has(b"CO"));

    let split_out = run_split_pages(&fixture, &split, &split_instructions);
    assert!(
        split_out.is_ok(),
        "split-pages failed on form-bad-co.pdf: {}",
        String::from_utf8_lossy(&split_out.error)
    );
    let split_doc = Document::load(&split).unwrap();
    let split_form = split_doc
        .dereference(split_doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(!split_form.has(b"CO"));

    // 2. Dangling /CO reference -> succeeds and output has no /CO
    let mut dangling_doc = Document::load(&fixture).unwrap();
    let form_id = dangling_doc
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_reference()
        .unwrap();
    dangling_doc
        .get_dictionary_mut(form_id)
        .unwrap()
        .set("CO", Object::Reference((999_999, 0)));
    dangling_doc.save(&dangling_input).unwrap();

    let extract_dangling = run_extract_pages(&dangling_input, &dangling_extract, "1");
    assert!(
        extract_dangling.is_ok(),
        "extract-pages failed on dangling /CO: {}",
        String::from_utf8_lossy(&extract_dangling.error)
    );
    let doc = Document::load(&dangling_extract).unwrap();
    let form = doc
        .dereference(doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(!form.has(b"CO"));

    let split_dangling = run_split_pages(&dangling_input, &dangling_split, &split_instructions);
    assert!(
        split_dangling.is_ok(),
        "split-pages failed on dangling /CO: {}",
        String::from_utf8_lossy(&split_dangling.error)
    );
    let doc = Document::load(&dangling_split).unwrap();
    let form = doc
        .dereference(doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(!form.has(b"CO"));

    // 3. Wrong non-null non-array /CO control -> still fails
    let mut wrong_doc = Document::load(&fixture).unwrap();
    wrong_doc
        .get_dictionary_mut(form_id)
        .unwrap()
        .set("CO", Object::Integer(17));
    wrong_doc.save(&wrong_co_input).unwrap();
    assert!(!run_extract_pages(&wrong_co_input, &wrong_co_extract, "1").is_ok());
    assert!(!run_split_pages(&wrong_co_input, &wrong_co_split, &split_instructions).is_ok());

    // 4. Malformed elements inside a valid /CO array keep per-entry filtering
    let mut elem_doc = Document::load(&fixture).unwrap();
    let fields = elem_doc
        .get_dictionary(form_id)
        .unwrap()
        .get(b"Fields")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let first_field = fields[0].clone();
    elem_doc.get_dictionary_mut(form_id).unwrap().set(
        "CO",
        Object::Array(vec![
            first_field,
            Object::Null,
            Object::Integer(42),
            Object::Reference((999_999, 0)),
        ]),
    );
    elem_doc.save(&malformed_elem_input).unwrap();
    let elem_out = run_extract_pages(&malformed_elem_input, &malformed_elem_extract, "1");
    assert!(
        elem_out.is_ok(),
        "extract-pages failed on /CO with malformed elements: {}",
        String::from_utf8_lossy(&elem_out.error)
    );
    let doc = Document::load(&malformed_elem_extract).unwrap();
    let form = doc
        .dereference(doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let co = form.get(b"CO").unwrap().as_array().unwrap();
    assert_eq!(co.len(), 1);

    // 5. Reference cycle on /CO propagates an error rather than folding to absent
    let cycle_input = temp_path("form-cycle-co", "pdf");
    let cycle_extract = temp_path("form-cycle-co-extract", "pdf");
    let _cycle_cleanup = Cleanup(vec![cycle_input.clone(), cycle_extract.clone()]);
    let mut cycle_doc = Document::load(&fixture).unwrap();
    let cycle_a = cycle_doc.new_object_id();
    let cycle_b = cycle_doc.new_object_id();
    cycle_doc.set_object(cycle_a, Object::Reference(cycle_b));
    cycle_doc.set_object(cycle_b, Object::Reference(cycle_a));
    cycle_doc
        .get_dictionary_mut(form_id)
        .unwrap()
        .set("CO", Object::Reference(cycle_a));
    cycle_doc.save(&cycle_input).unwrap();
    assert!(!run_extract_pages(&cycle_input, &cycle_extract, "1").is_ok());
}

#[test]
fn a_leftover_entry_in_the_field_tree_does_not_block_page_edits() {
    // Page 2 shows widget 23 of the field 22 "Inherited" and the field 25.
    const PARENT: (u32, u16) = (22, 0);
    const WIDGET: (u32, u16) = (23, 0);
    let missing = Object::Reference((999_999, 0));
    let widget = Object::Reference(WIDGET);
    let input = temp_path("form-leftover", "pdf");
    let output = temp_path("form-leftover-extract", "pdf");
    let _cleanup = Cleanup(vec![input.clone(), output.clone()]);
    let extract = |change: &dyn Fn(&mut Document)| {
        let mut document = Document::load(fixture_path("form-bad-co.pdf")).unwrap();
        change(&mut document);
        document.save(&input).unwrap();
        let reply = run_extract_pages(&input, &output, "2");
        reply
            .is_ok()
            .then(|| Document::load(&output).unwrap())
            .ok_or_else(|| String::from_utf8_lossy(&reply.error).into_owned())
    };
    let set_kids = |document: &mut Document, kids: Vec<Object>| {
        document
            .get_dictionary_mut(PARENT)
            .unwrap()
            .set("Kids", kids);
    };
    let listed = |document: &Document| {
        let form = document.catalog().unwrap().get(b"AcroForm").unwrap();
        let form = document.dereference(form).unwrap().1.as_dict().unwrap();
        let fields = document.dereference(form.get(b"Fields").unwrap()).unwrap();
        let mut names = Vec::new();
        for field in fields.1.as_array().unwrap() {
            let field = document.dereference(field).unwrap().1.as_dict().unwrap();
            let kids = field
                .get(b"Kids")
                .map_or(0, |kids| kids.as_array().unwrap().len());
            let name = field.get(b"T").unwrap().as_str().unwrap();
            names.push((String::from_utf8(name.to_vec()).unwrap(), kids));
        }
        names.sort();
        names
    };
    let whole = vec![("Inherited".to_owned(), 1), ("Unsigned".to_owned(), 0)];

    for leftover in [Object::Null, missing.clone(), widget.clone()] {
        let output = extract(&|document| {
            set_kids(document, vec![leftover.clone(), widget.clone()]);
        })
        .unwrap_or_else(|error| panic!("{leftover:?}: {error}"));
        assert_eq!(listed(&output), whole, "{leftover:?}");
    }

    let form = |document: &Document| {
        let form = document.catalog().unwrap().get(b"AcroForm").unwrap();
        form.as_reference().unwrap()
    };
    // The widget is listed in /Fields before the parent that owns it.
    let output = extract(&|document| {
        let form = form(document);
        let fields = document
            .get_dictionary_mut(form)
            .unwrap()
            .get_mut(b"Fields");
        fields
            .unwrap()
            .as_array_mut()
            .unwrap()
            .insert(0, widget.clone());
    })
    .unwrap();
    assert_eq!(listed(&output), whole);

    // The options of a button's widgets follow the widgets that are kept.
    let output = extract(&|document| {
        set_kids(document, vec![Object::Null, widget.clone()]);
        let parent = document.get_dictionary_mut(PARENT).unwrap();
        parent.set("FT", "Btn");
        parent.set(
            "Opt",
            vec![
                Object::string_literal("gone"),
                Object::string_literal("kept"),
            ],
        );
    })
    .unwrap();
    let parent = output
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .find(|field| {
            field
                .get(b"T")
                .is_ok_and(|name| name.as_str().ok() == Some(b"Inherited"))
        })
        .unwrap();
    let options = parent.get(b"Opt").unwrap().as_array().unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].as_str().unwrap(), b"kept");

    for no_form in [Object::Null, missing] {
        let output = extract(&|document| {
            let catalog = document.trailer.get(b"Root").unwrap().as_reference();
            document
                .get_dictionary_mut(catalog.unwrap())
                .unwrap()
                .set("AcroForm", no_form.clone());
        })
        .unwrap_or_else(|error| panic!("{no_form:?}: {error}"));
        assert!(!output.catalog().unwrap().has(b"AcroForm"));
    }

    // A field that is its own parent is still refused.
    let cycle = extract(&|document| {
        set_kids(document, vec![Object::Reference(PARENT), widget.clone()]);
    });
    assert!(cycle.unwrap_err().contains("cycle"));
}

#[test]
fn l50_conformance_xfa_null_and_dangling_are_false_while_real_and_damaged_stay_true() {
    let null_out = run_conformance(&fixture_path("xfa-null.pdf"));
    assert!(
        null_out.is_ok(),
        "{}",
        String::from_utf8_lossy(&null_out.error)
    );
    let null_facts: Value = serde_json::from_slice(&null_out.data).unwrap();
    assert_eq!(null_facts["hasAcroForm"], true);
    assert_eq!(null_facts["hasXfa"], false);

    let real_out = run_conformance(&fixture_path("forms-xfa.pdf"));
    assert!(
        real_out.is_ok(),
        "{}",
        String::from_utf8_lossy(&real_out.error)
    );
    let real_facts: Value = serde_json::from_slice(&real_out.data).unwrap();
    assert_eq!(real_facts["hasAcroForm"], true);
    assert_eq!(real_facts["hasXfa"], true);

    let dangling_pdf = temp_path("xfa-dangling", "pdf");
    let damaged_pdf = temp_path("xfa-damaged", "pdf");
    let _cleanup = Cleanup(vec![dangling_pdf.clone(), damaged_pdf.clone()]);

    let mut dangling = Document::load(fixture_path("xfa-null.pdf")).unwrap();
    let root_id = dangling
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    dangling
        .get_dictionary_mut(root_id)
        .unwrap()
        .get_mut(b"AcroForm")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("XFA", Object::Reference((999_999, 0)));
    dangling.save(&dangling_pdf).unwrap();
    let dangling_out = run_conformance(&dangling_pdf);
    assert!(dangling_out.is_ok());
    let dangling_facts: Value = serde_json::from_slice(&dangling_out.data).unwrap();
    assert_eq!(dangling_facts["hasXfa"], false);

    let mut damaged = Document::load(fixture_path("xfa-null.pdf")).unwrap();
    let root_id = damaged
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    damaged
        .get_dictionary_mut(root_id)
        .unwrap()
        .get_mut(b"AcroForm")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("XFA", Object::string_literal("corrupt-xfa-packet"));
    damaged.save(&damaged_pdf).unwrap();
    let damaged_out = run_conformance(&damaged_pdf);
    assert!(damaged_out.is_ok());
    let damaged_facts: Value = serde_json::from_slice(&damaged_out.data).unwrap();
    assert_eq!(damaged_facts["hasXfa"], true);
}

#[test]
fn l64_strings_fixture_matches_pdfjs_encodings_and_replaces_lone_surrogate() {
    let entries = parse_annotations(&fixture_path("strings.pdf"));
    assert_eq!(entries.len(), 8);

    let expected = [
        ("doc", "•†‡…—–ƒ⁄‹›−‰„“”‘’‚™ﬁﬂŁŒŠŸŽıłœšž"),
        ("be", "BE 日本 😀"),
        ("odd", "A"),
        ("escape", "AB"),
        ("le", "LE 日本 😀"),
        ("utf8", "UTF8 日本 😀"),
        ("windows", "café™Œ"),
        ("surrogate", "A\u{FFFD}"),
    ];
    for (name, expected_text) in expected {
        let entry = entries
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("missing strings entry {name}"));
        assert_eq!(entry["kind"], "note", "entry {name}");
        assert_eq!(entry["contents"], expected_text, "contents for {name}");
        assert_eq!(entry["author"], expected_text, "author for {name}");
    }
}
