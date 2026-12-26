use super::requests::{self, Op, Reply};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MODIFIED_AT: &str = "D:20261202000000Z";

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ws12a")
        .join(name)
}

fn ws03_fixture_path(name: &str) -> PathBuf {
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
        "evb-pdf-page-ops-ws12a-{label}-{}-{nonce}-{seq}.{extension}",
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

fn rect(left: f64, bottom: f64, right: f64, top: f64) -> Object {
    Object::Array(vec![
        Object::Real(left as f32),
        Object::Real(bottom as f32),
        Object::Real(right as f32),
        Object::Real(top as f32),
    ])
}

fn parse_annotations(input: &Path) -> Vec<Value> {
    parse_annotations_pages(input, None)
}

fn parse_annotations_pages(input: &Path, pages: Option<&str>) -> Vec<Value> {
    let output = temp_path("parse", "jsonl");
    let _cleanup = Cleanup(vec![output.clone()]);
    let pages = pages.map(requests::parse_pages).unwrap_or_default();
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input],
        Some(&output),
        0,
        &pages,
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

fn save_single_page_doc(annots: Vec<Object>) -> (Document, ObjectId, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => Object::Array(annots),
        },
    );
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    (doc, page_id, pages_id)
}

#[test]
fn l54_group_and_reply_cycle_are_not_editable_and_refuse_mutations_while_preserving_bytes() {
    // 1. group-annotation.pdf: primary (5), /RT /Group member (6), and /RT /R reply (7). The primary is
    //    shown read-only with its reply, the member stays foreign.
    let group_pdf = fixture_path("group-annotation.pdf");
    let group_entries = parse_annotations(&group_pdf);
    assert_eq!(group_entries.len(), 2, "entries: {group_entries:?}");
    let primary = group_entries
        .iter()
        .find(|entry| entry["objectNumber"] == 5)
        .unwrap();
    assert_eq!(primary["kind"], "note", "{primary}");
    assert_eq!(primary["readOnly"], true, "{primary}");
    assert_eq!(primary["replies"].as_array().unwrap().len(), 1, "{primary}");
    let mut group_ids: Vec<u64> = group_entries
        .iter()
        .map(|entry| entry["objectNumber"].as_u64().unwrap())
        .collect();
    group_ids.sort_unstable();
    group_ids.dedup();
    assert_eq!(group_ids, vec![5, 6], "no duplicate or dropped IDs");
    let group_member = group_entries
        .iter()
        .find(|entry| entry["objectNumber"] == 6)
        .unwrap();
    assert_eq!(group_member["kind"], "foreign", "{group_member}");
    assert!(
        group_member["reason"]
            .as_str()
            .unwrap()
            .contains("/RT /Group"),
        "{group_member}"
    );

    // 2. reply-cycle.pdf: both cycle members surface as foreign with real IDs
    let cycle_pdf = fixture_path("reply-cycle.pdf");
    let cycle_entries = parse_annotations(&cycle_pdf);
    assert_eq!(cycle_entries.len(), 2, "entries: {cycle_entries:?}");
    for entry in &cycle_entries {
        assert_eq!(entry["kind"], "foreign", "entry should be foreign: {entry}");
        assert!(
            entry["reason"].as_str().unwrap().contains("cycle"),
            "{entry}"
        );
    }
    let mut cycle_ids: Vec<u64> = cycle_entries
        .iter()
        .map(|entry| entry["objectNumber"].as_u64().unwrap())
        .collect();
    cycle_ids.sort_unstable();
    assert_eq!(cycle_ids, vec![5, 6]);

    // 3. nested-replies.pdf: ordinary nested replies stay in the root note's thread
    let nested_entries = parse_annotations(&fixture_path("nested-replies.pdf"));
    assert_eq!(nested_entries.len(), 1, "entries: {nested_entries:?}");
    assert_eq!(nested_entries[0]["kind"], "note");
    assert_eq!(nested_entries[0]["contents"], "Root");
    let replies = nested_entries[0]["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["contents"], "First reply");
    assert_eq!(replies[1]["contents"], "Nested reply");

    // 4. cross-page-reply.pdf: full parse attaches cross-page reply; scoped page-2 parse surfaces it foreign
    let cross_pdf = fixture_path("cross-page-reply.pdf");
    let cross_entries = parse_annotations(&cross_pdf);
    assert_eq!(cross_entries.len(), 1, "entries: {cross_entries:?}");
    assert_eq!(cross_entries[0]["kind"], "note");
    assert_eq!(cross_entries[0]["replies"].as_array().unwrap().len(), 1);
    assert_eq!(
        cross_entries[0]["replies"][0]["contents"],
        "reply on page two"
    );
    let scoped_page_two = parse_annotations_pages(&cross_pdf, Some("2"));
    assert_eq!(scoped_page_two.len(), 1, "scoped: {scoped_page_two:?}");
    assert_eq!(scoped_page_two[0]["kind"], "foreign");
    assert_eq!(scoped_page_two[0]["pageIndex"], 1);
    assert_eq!(scoped_page_two[0]["objectNumber"], 7);

    // 5. null-reply.pdf control from WS-03 continues to parse as an editable note
    let null_reply = parse_annotations(&ws03_fixture_path("null-reply.pdf"));
    assert_eq!(null_reply.len(), 1);
    assert_eq!(null_reply[0]["kind"], "note");

    // 6. Write admission refuses edit, geometry move, and delete on group primary,
    //    group member, reply-to-group, and cycle members
    for (fixture, ids) in [
        (&group_pdf, vec![5_u64, 6, 7]),
        (&cycle_pdf, vec![5_u64, 6]),
    ] {
        for id in ids {
            let out = temp_path("refuse-l54", "pdf");
            let _cleanup = Cleanup(vec![out.clone()]);
            let update_out = run_save_mutations(
                fixture,
                &out,
                &json!({
                    "updates": [{ "objectNumber": id, "generationNumber": 0, "text": "tampered" }]
                }),
                true,
            );
            assert!(
                !update_out.is_ok(),
                "update on {fixture:?} obj {id} must be refused"
            );

            let geom_out = run_save_mutations(
                fixture,
                &out,
                &json!({
                    "geometryUpdates": [{
                        "objectNumber": id,
                        "generationNumber": 0,
                        "pageIndex": 0,
                        "markerRect": { "left": 0.2, "top": 0.2, "width": 0.08, "height": 0.08 }
                    }]
                }),
                true,
            );
            assert!(
                !geom_out.is_ok(),
                "geometry update on {fixture:?} obj {id} must be refused"
            );

            let delete_out = run_save_mutations(
                fixture,
                &out,
                &json!({
                    "deletes": [{ "pageIndex": 0, "objectNumber": id, "generationNumber": 0 }]
                }),
                true,
            );
            assert!(
                !delete_out.is_ok(),
                "delete on {fixture:?} obj {id} must be refused"
            );
        }
    }

    // Stable-key delete against group primary name "parent" must also fail
    let stable_out = temp_path("refuse-group-stable", "pdf");
    let _cleanup = Cleanup(vec![stable_out.clone()]);
    let res = run_save_mutations(
        &group_pdf,
        &stable_out,
        &json!({ "deletes": [{ "pageIndex": 0, "stableKey": "parent" }] }),
        true,
    );
    assert!(!res.is_ok(), "stable-key delete of group primary must fail");

    // 7. Appending an unrelated note preserves original group/cycle objects byte-identically
    for (label, fixture, check_ids) in [
        ("group-append", &group_pdf, vec![(5, 0), (6, 0), (7, 0)]),
        ("cycle-append", &cycle_pdf, vec![(5, 0), (6, 0)]),
    ] {
        let before_doc = Document::load(fixture).unwrap();
        let before_bytes = fs::read(fixture).unwrap();
        let saved = temp_path(label, "pdf");
        let _cleanup = Cleanup(vec![saved.clone()]);
        let result = run_save_mutations(
            fixture,
            &saved,
            &json!({
                "notes": [{
                    "pageIndex": 0,
                    "stableKey": "evb-unrelated-note",
                    "text": "Unrelated note",
                    "author": "Tester",
                    "markerRect": { "left": 0.6, "top": 0.6, "width": 0.08, "height": 0.08 },
                    "color": "#ffeb3b",
                    "open": false
                }]
            }),
            true,
        );
        assert!(
            result.is_ok(),
            "append unrelated note failed on {label}: {}",
            String::from_utf8_lossy(&result.error)
        );
        let after_bytes = fs::read(&saved).unwrap();
        assert!(
            after_bytes.starts_with(&before_bytes),
            "incremental append must keep original prefix intact"
        );
        let appended_tail = &after_bytes[before_bytes.len()..];
        let after_doc = Document::load(&saved).unwrap();
        for id in check_ids {
            // None of the preserved group/cycle objects should be redefined in the appended revision.
            let marker = format!("{} {} obj", id.0, id.1);
            assert!(
                !String::from_utf8_lossy(appended_tail).contains(&marker),
                "{label}: appended tail must not rewrite preserved object {marker}"
            );
            assert_eq!(
                after_doc.get_object(id).unwrap(),
                before_doc.get_object(id).unwrap(),
                "{label}: preserved object {id:?} must remain identical"
            );
        }
    }
}

#[test]
fn l54_unreachable_tail_into_cycle_and_unsupported_rt_surface_as_foreign_and_refuse_popup_parent_edits(
) {
    let input = temp_path("l54-tail", "pdf");
    let _cleanup = Cleanup(vec![input.clone()]);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();

    let cycle_a = doc.new_object_id();
    let cycle_b = doc.new_object_id();
    let tail_c = doc.new_object_id();
    let custom_rt = doc.new_object_id();
    let popup_of_a = doc.new_object_id();

    doc.set_object(
        cycle_a,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(10.0, 10.0, 30.0, 30.0),
            "NM" => Object::string_literal("cycle-a"),
            "Contents" => Object::string_literal("Cycle A"),
            "IRT" => cycle_b, "RT" => "R", "Popup" => popup_of_a, "P" => page_id,
        },
    );
    doc.set_object(
        cycle_b,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(40.0, 10.0, 60.0, 30.0),
            "NM" => Object::string_literal("cycle-b"),
            "Contents" => Object::string_literal("Cycle B"),
            "IRT" => cycle_a, "RT" => "R", "P" => page_id,
        },
    );
    doc.set_object(
        tail_c,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(70.0, 10.0, 90.0, 30.0),
            "NM" => Object::string_literal("tail-c"),
            "Contents" => Object::string_literal("Tail C"),
            "IRT" => cycle_a, "P" => page_id,
        },
    );
    doc.set_object(
        custom_rt,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(100.0, 10.0, 120.0, 30.0),
            "NM" => Object::string_literal("custom-rt"),
            "Contents" => Object::string_literal("Custom RT"),
            "IRT" => cycle_a, "RT" => "CustomRel", "P" => page_id,
        },
    );
    doc.set_object(
        popup_of_a,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup",
            "Rect" => rect(10.0, 40.0, 110.0, 90.0),
            "Parent" => cycle_a, "P" => page_id,
        },
    );
    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![
                Object::Reference(cycle_a),
                Object::Reference(cycle_b),
                Object::Reference(tail_c),
                Object::Reference(custom_rt),
                Object::Reference(popup_of_a),
            ],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(&input).unwrap();

    let entries = parse_annotations(&input);
    assert_eq!(entries.len(), 4, "entries: {entries:?}");
    for entry in &entries {
        assert_eq!(entry["kind"], "foreign");
    }
    let tail_entry = entries
        .iter()
        .find(|entry| entry["objectNumber"] == tail_c.0)
        .unwrap();
    assert!(tail_entry["reason"].as_str().unwrap().contains("cycle"));
    let custom_entry = entries
        .iter()
        .find(|entry| entry["objectNumber"] == custom_rt.0)
        .unwrap();
    assert!(custom_entry["reason"]
        .as_str()
        .unwrap()
        .contains("CustomRel"));

    // Targeting the popup of a cycle member must also be refused for edit & delete
    let out = temp_path("l54-tail-popup-refuse", "pdf");
    let _cleanup2 = Cleanup(vec![out.clone()]);
    assert!(!run_save_mutations(
        &input,
        &out,
        &json!({ "updates": [{ "objectNumber": popup_of_a.0, "generationNumber": 0, "text": "x" }] }),
        true,
    )
    .is_ok());
    assert!(!run_save_mutations(
        &input,
        &out,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": popup_of_a.0, "generationNumber": 0 }] }),
        true,
    )
    .is_ok());
    assert!(!run_save_mutations(
        &input,
        &out,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": tail_c.0, "generationNumber": 0 }] }),
        true,
    )
    .is_ok());
}

#[test]
fn l56_transparent_shape_stroke_distinguishes_empty_c_from_missing_and_round_trips() {
    // 1. Supplied color-transparent.pdf fixture
    let fixture = fixture_path("color-transparent.pdf");
    let entries = parse_annotations(&fixture);
    assert_eq!(entries.len(), 1, "entries: {entries:?}");
    assert_eq!(entries[0]["kind"], "shape");
    assert_eq!(entries[0]["color"], "transparent");
    assert!(entries[0]["fillColor"].is_null());

    // 2. Direct empty /C, indirect empty /C, missing /C, null /C, malformed /C,
    //    Square & Circle with visible fill + transparent stroke, transparent Line,
    //    and closed-arrow with unequal visible interior (stays foreign)
    let input = temp_path("l56-controls", "pdf");
    let saved = temp_path("l56-saved", "pdf");
    let recolored = temp_path("l56-recolored", "pdf");
    let _cleanup = Cleanup(vec![input.clone(), saved.clone(), recolored.clone()]);

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let indirect_empty_c = doc.add_object(Object::Array(Vec::new()));

    let square_filled_transparent = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => rect(20.0, 20.0, 80.0, 60.0),
        "NM" => Object::string_literal("sq-filled-trans"),
        "C" => Object::Array(Vec::new()),
        "IC" => vec![0.into(), 1.into(), 0.into()],
        "Border" => vec![0.into(), 0.into(), 3.into()],
        "P" => page_id,
    });
    let circle_indirect_empty = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Circle", "F" => 4,
        "Rect" => rect(90.0, 20.0, 150.0, 60.0),
        "NM" => Object::string_literal("circ-ind-trans"),
        "C" => Object::Reference(indirect_empty_c),
        "IC" => vec![0.into(), 0.into(), 1.into()],
        "Border" => vec![0.into(), 0.into(), 2.into()],
        "P" => page_id,
    });
    let missing_c = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => rect(20.0, 70.0, 60.0, 100.0),
        "NM" => Object::string_literal("sq-missing-c"),
        "P" => page_id,
    });
    let null_c = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => rect(70.0, 70.0, 110.0, 100.0),
        "NM" => Object::string_literal("sq-null-c"),
        "C" => Object::Null,
        "P" => page_id,
    });
    let malformed_c = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => rect(120.0, 70.0, 160.0, 100.0),
        "NM" => Object::string_literal("sq-bad-c"),
        "C" => vec![Object::Integer(1), Object::Integer(2)],
        "P" => page_id,
    });
    let transparent_line = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Line", "F" => 4,
        "Rect" => rect(20.0, 110.0, 100.0, 130.0),
        "L" => vec![20.into(), 110.into(), 100.into(), 130.into()],
        "NM" => Object::string_literal("line-trans"),
        "C" => Object::Array(Vec::new()),
        "P" => page_id,
    });
    let closed_arrow_opaque = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Line", "F" => 4,
        "Rect" => rect(20.0, 140.0, 120.0, 160.0),
        "L" => vec![20.into(), 145.into(), 120.into(), 155.into()],
        "LE" => vec![Object::Name(b"None".to_vec()), Object::Name(b"ClosedArrow".to_vec())],
        "NM" => Object::string_literal("arrow-closed"),
        "C" => vec![1.into(), 0.into(), 0.into()],
        "IC" => vec![1.into(), 0.into(), 0.into()],
        "P" => page_id,
    });
    let stale_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => rect(20.0, 140.0, 120.0, 160.0),
        },
        b"1 0 0 RG 20 145 m 120 155 l S".to_vec(),
    ));
    doc.get_dictionary_mut(closed_arrow_opaque)
        .unwrap()
        .set("AP", dictionary! { "N" => stale_ap });
    let closed_arrow_unequal = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Line", "F" => 4,
        "Rect" => rect(130.0, 140.0, 220.0, 160.0),
        "L" => vec![130.into(), 145.into(), 220.into(), 155.into()],
        "LE" => vec![Object::Name(b"None".to_vec()), Object::Name(b"ClosedArrow".to_vec())],
        "NM" => Object::string_literal("arrow-unequal"),
        "C" => Object::Array(Vec::new()),
        "IC" => vec![1.into(), 0.into(), 0.into()],
        "P" => page_id,
    });

    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![
                Object::Reference(square_filled_transparent),
                Object::Reference(circle_indirect_empty),
                Object::Reference(missing_c),
                Object::Reference(null_c),
                Object::Reference(malformed_c),
                Object::Reference(transparent_line),
                Object::Reference(closed_arrow_opaque),
                Object::Reference(closed_arrow_unequal),
            ],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(&input).unwrap();

    let parsed = parse_annotations(&input);
    let by_name = |name: &str| {
        parsed
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("missing entry {name} in {parsed:?}"))
    };
    assert_eq!(by_name("sq-filled-trans")["kind"], "shape");
    assert_eq!(by_name("sq-filled-trans")["color"], "transparent");
    assert_eq!(by_name("sq-filled-trans")["fillColor"], "#00ff00");

    assert_eq!(by_name("circ-ind-trans")["kind"], "shape");
    assert_eq!(by_name("circ-ind-trans")["color"], "transparent");
    assert_eq!(by_name("circ-ind-trans")["fillColor"], "#0000ff");

    assert_eq!(by_name("sq-missing-c")["color"], "#ff0000");
    assert_eq!(by_name("sq-null-c")["color"], "#ff0000");
    assert_eq!(by_name("sq-bad-c")["color"], "#ff0000");

    assert_eq!(by_name("line-trans")["kind"], "shape");
    assert_eq!(by_name("line-trans")["color"], "transparent");

    assert_eq!(by_name("arrow-closed")["kind"], "shape");
    assert_eq!(by_name("arrow-unequal")["kind"], "foreign");

    // 3. Round-trip save: move transparent Square, recolor closed arrow to transparent,
    //    and create a transparent managed Ink shape
    let res = run_save_mutations(
        &input,
        &saved,
        &json!({
            "shapes": {
                "totalPages": 1,
                "shapes": [
                    {
                        "pageIndex": 0,
                        "annotationId": format!("{} {} R", square_filled_transparent.0, square_filled_transparent.1),
                        "type": "rectangle",
                        "pdfSubtype": "Square",
                        "x": 0.15, "y": 0.55, "width": 0.25, "height": 0.22,
                        "color": "transparent",
                        "fillColor": "#00ff00",
                        "opacity": 1.0,
                        "strokeWidth": 3.0
                    },
                    {
                        "pageIndex": 0,
                        "annotationId": format!("{} {} R", closed_arrow_opaque.0, closed_arrow_opaque.1),
                        "type": "arrow",
                        "pdfSubtype": "Line",
                        "x": 0.1, "y": 0.15, "width": 0.4, "height": 0.05,
                        "x2": 0.5, "y2": 0.1,
                        "color": "transparent",
                        "opacity": 1.0,
                        "strokeWidth": 2.0,
                        "lineStartStyle": "none",
                        "lineEndStyle": "closedArrow"
                    },
                    {
                        "pageIndex": 0,
                        "stableKey": "evb-shape:trans-ink",
                        "type": "polyline",
                        "pdfSubtype": "Ink",
                        "x": 0.2, "y": 0.2, "width": 0.2, "height": 0.1,
                        "color": "transparent",
                        "opacity": 1.0,
                        "strokeWidth": 2.0,
                        "points": [{"x": 0.2, "y": 0.2}, {"x": 0.4, "y": 0.3}],
                        "strokes": [[{"x": 0.2, "y": 0.2}, {"x": 0.4, "y": 0.3}]]
                    }
                ]
            }
        }),
        true,
    );
    assert!(
        res.is_ok(),
        "transparent shape save failed: {}",
        String::from_utf8_lossy(&res.error)
    );

    let saved_doc = Document::load(&saved).unwrap();
    // Square keeps /C [] and /IC [0 1 0]
    let saved_sq = saved_doc.get_dictionary(square_filled_transparent).unwrap();
    assert_eq!(saved_sq.get(b"C").unwrap().as_array().unwrap().len(), 0);
    assert_eq!(saved_sq.get(b"IC").unwrap().as_array().unwrap().len(), 3);
    // Closed arrow recolored to transparent writes /C [], /IC [], and drops stale /AP
    let saved_arrow = saved_doc.get_dictionary(closed_arrow_opaque).unwrap();
    assert_eq!(saved_arrow.get(b"C").unwrap().as_array().unwrap().len(), 0);
    assert_eq!(saved_arrow.get(b"IC").unwrap().as_array().unwrap().len(), 0);
    assert!(saved_arrow.get(b"AP").is_err(), "stale AP must be removed");
    // Transparent Ink has /C [] and a structurally valid empty Form XObject /AP /N
    let saved_parsed = parse_annotations(&saved);
    let ink_entry = saved_parsed
        .iter()
        .find(|entry| entry["stableKey"] == "evb-shape:trans-ink")
        .unwrap();
    assert_eq!(ink_entry["kind"], "shape");
    assert_eq!(ink_entry["color"], "transparent");
    let ink_id = (ink_entry["objectNumber"].as_u64().unwrap() as u32, 0);
    let ink_dict = saved_doc.get_dictionary(ink_id).unwrap();
    assert_eq!(ink_dict.get(b"C").unwrap().as_array().unwrap().len(), 0);
    let ink_ap_ref = ink_dict
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    let ink_ap_stream = saved_doc
        .get_object(ink_ap_ref)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        ink_ap_stream
            .dict
            .get(b"Subtype")
            .unwrap()
            .as_name()
            .unwrap(),
        b"Form"
    );
    assert!(
        ink_ap_stream.content.is_empty(),
        "transparent Ink AP must have no paint"
    );

    // 4. Recolor transparent Square and transparent Line to opaque RGB and round-trip
    let recolor_res = run_save_mutations(
        &saved,
        &recolored,
        &json!({
            "shapes": {
                "totalPages": 1,
                "shapes": [
                    {
                        "pageIndex": 0,
                        "annotationId": format!("{} {} R", square_filled_transparent.0, square_filled_transparent.1),
                        "type": "rectangle",
                        "pdfSubtype": "Square",
                        "x": 0.15, "y": 0.55, "width": 0.25, "height": 0.22,
                        "color": "#112233",
                        "fillColor": "#00ff00",
                        "opacity": 1.0,
                        "strokeWidth": 3.0
                    },
                    {
                        "pageIndex": 0,
                        "annotationId": format!("{} {} R", transparent_line.0, transparent_line.1),
                        "type": "line",
                        "pdfSubtype": "Line",
                        "x": 0.1, "y": 0.25, "width": 0.3, "height": 0.1,
                        "x2": 0.4, "y2": 0.35,
                        "color": "#336699",
                        "opacity": 1.0,
                        "strokeWidth": 2.0
                    }
                ]
            }
        }),
        true,
    );
    assert!(
        recolor_res.is_ok(),
        "opaque recolor failed: {}",
        String::from_utf8_lossy(&recolor_res.error)
    );
    let recolored_parsed = parse_annotations(&recolored);
    let sq_after = recolored_parsed
        .iter()
        .find(|entry| entry["objectNumber"] == square_filled_transparent.0)
        .unwrap();
    assert_eq!(sq_after["color"], "#112233");
    let line_after = recolored_parsed
        .iter()
        .find(|entry| entry["objectNumber"] == transparent_line.0)
        .unwrap();
    assert_eq!(line_after["color"], "#336699");
}

#[test]
fn l63_shared_popup_ownership_same_page_cross_page_alias_inline_and_shapes() {
    // 1. Supplied shared-popup.pdf: 5 (A) and 6 (B) both reference popup 7 (/Parent 5 0 R)
    let fixture = fixture_path("shared-popup.pdf");

    // 1a. Delete A (5 0): popup 7 stays listed, /Parent repoints to B (6 0)
    let del_a = temp_path("l63-del-a", "pdf");
    let _c1 = Cleanup(vec![del_a.clone()]);
    let out = run_save_mutations(
        &fixture,
        &del_a,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": 5, "generationNumber": 0 }] }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let doc_a = Document::load(&del_a).unwrap();
    let page_id = *doc_a.get_pages().values().next().unwrap();
    let annots_a = doc_a
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(!annots_a.contains(&Object::Reference((5, 0))));
    assert!(annots_a.contains(&Object::Reference((6, 0))));
    assert!(annots_a.contains(&Object::Reference((7, 0))));
    assert_eq!(
        doc_a
            .get_dictionary((7, 0))
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        (6, 0)
    );

    // 1b. Delete B (6 0): popup 7 stays listed, /Parent remains A (5 0)
    let del_b = temp_path("l63-del-b", "pdf");
    let _c2 = Cleanup(vec![del_b.clone()]);
    let out = run_save_mutations(
        &fixture,
        &del_b,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": 6, "generationNumber": 0 }] }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let doc_b = Document::load(&del_b).unwrap();
    let page_id = *doc_b.get_pages().values().next().unwrap();
    let annots_b = doc_b
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(annots_b.contains(&Object::Reference((5, 0))));
    assert!(!annots_b.contains(&Object::Reference((6, 0))));
    assert!(annots_b.contains(&Object::Reference((7, 0))));
    assert_eq!(
        doc_b
            .get_dictionary((7, 0))
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        (5, 0)
    );

    // 1c. Delete BOTH A and B in one batch: popup 7 is removed and freed
    let del_both = temp_path("l63-del-both", "pdf");
    let _c3 = Cleanup(vec![del_both.clone()]);
    let out = run_save_mutations(
        &fixture,
        &del_both,
        &json!({
            "deletes": [
                { "pageIndex": 0, "objectNumber": 5, "generationNumber": 0 },
                { "pageIndex": 0, "objectNumber": 6, "generationNumber": 0 }
            ]
        }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let doc_both = Document::load(&del_both).unwrap();
    let page_id = *doc_both.get_pages().values().next().unwrap();
    let annots_both = doc_both
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(!annots_both.contains(&Object::Reference((5, 0))));
    assert!(!annots_both.contains(&Object::Reference((6, 0))));
    assert!(!annots_both.contains(&Object::Reference((7, 0))));
    assert!(doc_both.get_dictionary((7, 0)).is_err());

    // 1d. Target popup 7 directly: deletes logical parent A (5 0), retains popup 7 with /Parent 6 0 R
    let del_popup = temp_path("l63-del-popup", "pdf");
    let _c4 = Cleanup(vec![del_popup.clone()]);
    let out = run_save_mutations(
        &fixture,
        &del_popup,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": 7, "generationNumber": 0 }] }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let doc_p = Document::load(&del_popup).unwrap();
    assert!(doc_p.get_dictionary((5, 0)).is_err());
    assert!(doc_p.get_dictionary((6, 0)).is_ok());
    assert_eq!(
        doc_p
            .get_dictionary((7, 0))
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        (6, 0)
    );

    // 2. Cross-page shared popup + alias + deterministic smallest surviving ID
    let cross_input = temp_path("l63-cross", "pdf");
    let cross_out = temp_path("l63-cross-out", "pdf");
    let _c5 = Cleanup(vec![cross_input.clone(), cross_out.clone()]);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page1 = doc.new_object_id();
    let page2 = doc.new_object_id();
    let popup_id = doc.new_object_id();
    let popup_alias = doc.add_object(Object::Reference(popup_id));
    let owner_a = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(10.0, 10.0, 30.0, 30.0),
        "Contents" => Object::string_literal("Owner A"),
        "Popup" => popup_alias, "P" => page1,
    });
    let owner_c_smaller = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(40.0, 10.0, 60.0, 30.0),
        "Contents" => Object::string_literal("Owner C"),
        "Popup" => popup_id, "P" => page2,
    });
    let owner_b_larger = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(70.0, 10.0, 90.0, 30.0),
        "Contents" => Object::string_literal("Owner B"),
        "Popup" => popup_alias, "P" => page2,
    });
    doc.set_object(
        popup_id,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup",
            "Rect" => rect(20.0, 40.0, 120.0, 90.0),
            "Parent" => owner_a, "P" => page1,
        },
    );
    doc.set_object(
        page1,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![Object::Reference(owner_a), Object::Reference(popup_alias)],
        },
    );
    doc.set_object(
        page2,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![Object::Reference(owner_b_larger), Object::Reference(owner_c_smaller)],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page1), Object::Reference(page2)],
            "Count" => 2,
        },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    doc.save(&cross_input).unwrap();

    // Delete via shared popup alias: deletes owner_a, retains popup_id, repoints to smallest surviving ID (owner_c_smaller)
    let out = run_save_mutations(
        &cross_input,
        &cross_out,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": popup_alias.0, "generationNumber": 0 }] }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let reloaded = Document::load(&cross_out).unwrap();
    assert!(reloaded.get_dictionary(owner_a).is_err());
    assert!(reloaded.get_dictionary(owner_b_larger).is_ok());
    assert!(reloaded.get_dictionary(owner_c_smaller).is_ok());
    assert_eq!(
        reloaded
            .get_dictionary(popup_id)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        owner_c_smaller.min(owner_b_larger)
    );

    // 3. Inline survivor control: deleting indirect owner retains popup and removes stale /Parent
    let inline_input = temp_path("l63-inline", "pdf");
    let inline_out = temp_path("l63-inline-out", "pdf");
    let _c6 = Cleanup(vec![inline_input.clone(), inline_out.clone()]);
    let mut idoc = Document::with_version("1.7");
    let ipages = idoc.new_object_id();
    let ipage = idoc.new_object_id();
    let ipopup = idoc.new_object_id();
    let indirect_owner = idoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(10.0, 10.0, 30.0, 30.0),
        "Contents" => Object::string_literal("Indirect owner"),
        "Popup" => ipopup, "P" => ipage,
    });
    idoc.set_object(
        ipopup,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup",
            "Rect" => rect(20.0, 40.0, 120.0, 90.0),
            "Parent" => indirect_owner, "P" => ipage,
        },
    );
    let inline_owner = Object::Dictionary(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(50.0, 10.0, 70.0, 30.0),
        "Contents" => Object::string_literal("Inline survivor"),
        "Popup" => ipopup,
    });
    idoc.set_object(
        ipage,
        dictionary! {
            "Type" => "Page", "Parent" => ipages,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![Object::Reference(indirect_owner), Object::Reference(ipopup), inline_owner],
        },
    );
    idoc.set_object(
        ipages,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(ipage)], "Count" => 1 },
    );
    let icat = idoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => ipages });
    idoc.trailer.set("Root", icat);
    idoc.save(&inline_input).unwrap();

    let out = run_save_mutations(
        &inline_input,
        &inline_out,
        &json!({ "deletes": [{ "pageIndex": 0, "objectNumber": indirect_owner.0, "generationNumber": 0 }] }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let ireloaded = Document::load(&inline_out).unwrap();
    assert!(ireloaded.get_dictionary(indirect_owner).is_err());
    let kept_popup = ireloaded.get_dictionary(ipopup).unwrap();
    assert!(
        kept_popup.get(b"Parent").is_err(),
        "stale /Parent must be removed when only inline owners survive"
    );

    // 4. Shape delete path shares the same popup ownership finalization
    let shape_input = temp_path("l63-shape", "pdf");
    let shape_out = temp_path("l63-shape-out", "pdf");
    let _c7 = Cleanup(vec![shape_input.clone(), shape_out.clone()]);
    let mut sdoc = Document::with_version("1.7");
    let spages = sdoc.new_object_id();
    let spage = sdoc.new_object_id();
    let spopup = sdoc.new_object_id();
    let shape_a = sdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => rect(10.0, 10.0, 50.0, 50.0),
        "C" => vec![1.into(), 0.into(), 0.into()],
        "Popup" => spopup, "P" => spage,
    });
    let note_survivor = sdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => rect(60.0, 10.0, 80.0, 30.0),
        "Contents" => Object::string_literal("Surviving note"),
        "Popup" => spopup, "P" => spage,
    });
    sdoc.set_object(
        spopup,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup",
            "Rect" => rect(20.0, 60.0, 120.0, 100.0),
            "Parent" => shape_a, "P" => spage,
        },
    );
    sdoc.set_object(
        spage,
        dictionary! {
            "Type" => "Page", "Parent" => spages,
            "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
            "Annots" => vec![Object::Reference(shape_a), Object::Reference(note_survivor), Object::Reference(spopup)],
        },
    );
    sdoc.set_object(
        spages,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(spage)], "Count" => 1 },
    );
    let scat = sdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => spages });
    sdoc.trailer.set("Root", scat);
    sdoc.save(&shape_input).unwrap();

    let out = run_save_mutations(
        &shape_input,
        &shape_out,
        &json!({
            "shapes": {
                "totalPages": 1,
                "shapes": [],
                "deletedAnnotationIds": [format!("{} {} R", shape_a.0, shape_a.1)]
            }
        }),
        true,
    );
    assert!(out.is_ok(), "{}", String::from_utf8_lossy(&out.error));
    let sreloaded = Document::load(&shape_out).unwrap();
    let spage_annots = sreloaded
        .get_dictionary(spage)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(!spage_annots.contains(&Object::Reference(shape_a)));
    assert!(spage_annots.contains(&Object::Reference(spopup)));
    assert_eq!(
        sreloaded
            .get_dictionary(spopup)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        note_survivor
    );
}

#[test]
fn l62a_inline_annotations_use_inline_key_without_0r0_and_reject_zero_object_mutations() {
    // 1. inline.pdf: inline /Text comment is parsed as a read-only note with inlineKey
    let inline_pdf = fixture_path("inline.pdf");
    let entries = parse_annotations(&inline_pdf);
    assert_eq!(entries.len(), 1, "entries: {entries:?}");
    let entry = &entries[0];
    assert_eq!(entry["kind"], "note");
    assert_eq!(entry["readOnly"], true);
    assert_eq!(entry["pageIndex"], 0);
    assert_eq!(entry["inlineKey"], "inline:0:0");
    assert_eq!(entry["name"], "note");
    assert!(entry.get("objectNumber").is_none());
    assert!(entry.get("generationNumber").is_none());
    let raw_json = serde_json::to_string(&entries).unwrap();
    assert!(!raw_json.contains("0R0"), "must never emit 0R0: {raw_json}");

    // 2. annot-ids.pdf: gen-1 indirect note, inline note at slot 1, gen-0 indirect note
    let annot_ids_pdf = fixture_path("annot-ids.pdf");
    let entries = parse_annotations(&annot_ids_pdf);
    assert_eq!(entries.len(), 3, "entries: {entries:?}");
    assert_eq!(entries[0]["kind"], "note");
    assert_eq!(entries[0]["objectNumber"], 8);
    assert_eq!(entries[0]["generationNumber"], 1);
    assert_eq!(entries[1]["kind"], "note");
    assert_eq!(entries[1]["readOnly"], true);
    assert_eq!(entries[1]["inlineKey"], "inline:0:1");
    assert_eq!(entries[1]["name"], "inline-note");
    assert!(entries[1].get("objectNumber").is_none());
    assert!(entries[1].get("generationNumber").is_none());
    assert_eq!(entries[2]["kind"], "note");
    assert_eq!(entries[2]["objectNumber"], 9);
    assert_eq!(entries[2]["generationNumber"], 0);

    // 3. Inline dictionary without /NM falls back to inlineKey as display name;
    //    non-note inline dictionaries (/Square) stay on the foreign path.
    let nameless_pdf = temp_path("l62a-nameless", "pdf");
    let _c0 = Cleanup(vec![nameless_pdf.clone()]);
    let (mut doc, _, _) = save_single_page_doc(vec![
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(10.0, 10.0, 30.0, 30.0),
            "Contents" => Object::string_literal("Nameless inline"),
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Square",
            "Rect" => rect(40.0, 40.0, 80.0, 80.0),
            "NM" => Object::string_literal("inline-square"),
        }),
    ]);
    doc.save(&nameless_pdf).unwrap();
    let nameless_entries = parse_annotations(&nameless_pdf);
    assert_eq!(nameless_entries.len(), 2);
    assert_eq!(nameless_entries[0]["kind"], "note");
    assert_eq!(nameless_entries[0]["readOnly"], true);
    assert_eq!(nameless_entries[0]["inlineKey"], "inline:0:0");
    assert_eq!(nameless_entries[0]["name"], "inline:0:0");
    assert_eq!(nameless_entries[0]["contents"], "Nameless inline");
    assert_eq!(nameless_entries[1]["kind"], "foreign");
    assert_eq!(nameless_entries[1]["inlineKey"], "inline:0:1");
    assert_eq!(nameless_entries[1]["name"], "inline-square");
    assert_eq!(nameless_entries[1]["subtype"], "Square");

    // 4. Forced mutations with objectNumber 0 or inline key fail cleanly without mentioning 0R0
    let out = temp_path("l62a-refuse", "pdf");
    let _c1 = Cleanup(vec![out.clone()]);
    for payload in [
        json!({ "updates": [{ "objectNumber": 0, "generationNumber": 0, "text": "x" }] }),
        json!({
            "geometryUpdates": [{
                "objectNumber": 0, "generationNumber": 0, "pageIndex": 0,
                "markerRect": { "left": 0.1, "top": 0.1, "width": 0.08, "height": 0.08 }
            }]
        }),
        json!({ "deletes": [{ "pageIndex": 0, "objectNumber": 0, "generationNumber": 0 }] }),
        json!({ "deletes": [{ "pageIndex": 0, "stableKey": "inline:0:0" }] }),
        json!({ "deletes": [{ "pageIndex": 0, "stableKey": "note" }] }),
    ] {
        let res = run_save_mutations(&inline_pdf, &out, &payload, true);
        assert!(!res.is_ok(), "forced inline mutation must fail: {payload}");
        let stderr = String::from_utf8_lossy(&res.error);
        assert!(
            !stderr.contains("0R0"),
            "error must not mention synthetic 0R0: {stderr}"
        );
    }

    // 5. Appending an unrelated note to inline.pdf preserves the inline dictionary intact
    let appended = temp_path("l62a-append", "pdf");
    let _c2 = Cleanup(vec![appended.clone()]);
    let res = run_save_mutations(
        &inline_pdf,
        &appended,
        &json!({
            "notes": [{
                "pageIndex": 0,
                "stableKey": "evb-added-note",
                "text": "Added beside inline",
                "author": "Tester",
                "markerRect": { "left": 0.5, "top": 0.5, "width": 0.08, "height": 0.08 },
                "color": "#ffeb3b",
                "open": false
            }]
        }),
        true,
    );
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let after = parse_annotations(&appended);
    assert_eq!(after.len(), 2, "after: {after:?}");
    assert_eq!(after[0]["kind"], "note");
    assert_eq!(after[0]["readOnly"], true);
    assert_eq!(after[0]["inlineKey"], "inline:0:0");
    assert_eq!(after[0]["name"], "note");
    assert_eq!(after[1]["kind"], "note");
    assert_eq!(after[1]["contents"], "Added beside inline");
}

/// Comments written directly in a page's `/Annots` list are not shown, so nobody would notice
/// their loss. Save, page moves and Extract keep every key of them.
#[test]
fn comments_written_in_the_page_list_survive_save_page_moves_and_extract() {
    let inline = |text: &str| {
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect(10.0, 10.0, 30.0, 30.0),
            "Contents" => Object::string_literal(text),
            "T" => Object::string_literal("Reader"),
            "C" => vec![1.into(), 0.into(), 0.into()],
            "PrivateKey" => Object::string_literal("kept"),
        }
    };
    let input = temp_path("inline-kept", "pdf");
    let saved = temp_path("inline-kept-saved", "pdf");
    let _inputs = Cleanup(vec![input.clone(), saved.clone()]);
    let (mut doc, first, pages) =
        save_single_page_doc(vec![Object::Dictionary(inline("On page one"))]);
    let second = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => rect(0.0, 0.0, 240.0, 180.0),
        "Annots" => vec![Object::Dictionary(inline("On page two"))],
    });
    doc.get_dictionary_mut(pages).unwrap().set(
        "Kids",
        vec![Object::Reference(first), Object::Reference(second)],
    );
    doc.get_dictionary_mut(pages).unwrap().set("Count", 2);
    doc.save(&input).unwrap();

    // Both pages must hold their own comment, unchanged and still in the list itself.
    let assert_kept = |file: &Path, expected: &[&str]| {
        let doc = Document::load(file).unwrap();
        let pages: Vec<_> = doc.get_pages().into_values().collect();
        assert_eq!(pages.len(), expected.len());
        for (page, text) in pages.into_iter().zip(expected) {
            let page = doc.get_dictionary(page).unwrap();
            let (_, list) = doc.dereference(page.get(b"Annots").unwrap()).unwrap();
            let kept = list
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| doc.dereference(entry).unwrap().1.as_dict().unwrap())
                .filter(|entry| entry.has(b"PrivateKey"))
                .collect::<Vec<_>>();
            assert_eq!(kept.len(), 1, "{text}");
            let wanted = inline(text);
            for (key, value) in wanted.iter().filter(|(key, _)| *key != b"Rect") {
                assert_eq!(kept[0].get(key).unwrap(), value, "{text}");
            }
            let edges = |entry: &lopdf::Dictionary| -> Vec<f32> {
                let edges = entry.get(b"Rect").unwrap().as_array().unwrap();
                edges.iter().map(|edge| edge.as_float().unwrap()).collect()
            };
            assert_eq!(edges(kept[0]), edges(&wanted), "{text}");
        }
    };

    let reply = run_save_mutations(
        &input,
        &saved,
        &json!({"notes": [{
            "pageIndex": 0, "stableKey": "new-note", "text": "New", "author": "Tester",
            "markerRect": {"left": 0.5, "top": 0.5, "width": 0.08, "height": 0.08},
            "color": "#ffeb3b", "open": false
        }]}),
        true,
    );
    assert!(reply.is_ok(), "{}", String::from_utf8_lossy(&reply.error));
    assert_kept(&saved, &["On page one", "On page two"]);

    for (operation, pages, expected) in [
        (
            Op::ReorderPages,
            vec![2, 1],
            vec!["On page two", "On page one"],
        ),
        (Op::ExtractPages, vec![2], vec!["On page two"]),
        (Op::DeletePages, vec![1], vec!["On page two"]),
    ] {
        let output = temp_path("inline-kept-pages", "pdf");
        let _output = Cleanup(vec![output.clone()]);
        let reply = requests::run(operation, &[&saved], Some(&output), 0, &pages, b"");
        assert!(reply.is_ok(), "{}", String::from_utf8_lossy(&reply.error));
        assert_kept(&output, &expected);
    }
}
