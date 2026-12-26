use super::{edits, read_viewer_slice};
use crate::page_geometry::number_object;
use crate::pdf_source::ByteSource;
use crate::types::format_pdf_object_ref;
use crate::types::PdfObjectSource;
use base64::Engine as _;
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use serde_json::json;
use std::cell::RefCell;
use std::error::Error;
use std::io::{self, Write};

struct RecordingSource<'a> {
    bytes: &'a [u8],
    reads: RefCell<Vec<(u64, u64)>>,
}

impl<'a> RecordingSource<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reads: RefCell::new(Vec::new()),
        }
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        assert!(start < end);
        self.reads.borrow().iter().any(|&(r_start, r_len)| {
            let r_end = r_start.saturating_add(r_len);
            r_start < end && start < r_end
        })
    }
}

impl ByteSource for RecordingSource<'_> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, buffer.len() as u64));
        self.bytes.read_at(offset, buffer)
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, len));
        self.bytes.copy_range(offset, len, output)
    }
}

fn save_pdf(doc: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn build_writer_pdf(boxes: &[(&str, &str, [f64; 4])]) -> Vec<u8> {
    let text_boxes: Vec<serde_json::Value> = boxes
        .iter()
        .map(|(key, text, rect)| {
            json!({
                "textBox": {
                    "pageIndex": 0,
                    "stableKey": key,
                    "text": text,
                    "rect": rect,
                    "rotation": 0,
                    "fontSize": 14,
                    "color": [17, 24, 39]
                }
            })
        })
        .collect();
    let request_json = json!({
        "page": { "view": [0, 0, 612, 792], "rotation": 0, "userUnit": 1 },
        "textBoxes": text_boxes,
    });
    let bytes = serde_json::to_vec(&request_json).unwrap();
    let request = crate::parse_text_box_appearance_request(&bytes).unwrap();
    crate::build_text_box_appearance_pdf(request).unwrap().data
}

fn form_ap_stream(doc: &mut Document, bbox: [f64; 4], content: &[u8]) -> ObjectId {
    doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "FormType" => 1,
            "BBox" => vec![
                number_object(bbox[0]),
                number_object(bbox[1]),
                number_object(bbox[2]),
                number_object(bbox[3]),
            ],
            "Resources" => dictionary! {},
        },
        content.to_vec(),
    ))
}

fn add_spacer_stream(doc: &mut Document, bytes: usize) {
    doc.add_object(Stream::new(Dictionary::new(), vec![b' '; bytes]));
}

fn flattened_xobject_draw_order(slice_doc: &Document) -> Vec<(String, Vec<u8>)> {
    let page_id = *slice_doc.get_pages().get(&1).expect("page 1");
    let page = slice_doc.get_dictionary(page_id).expect("page dict");
    assert!(!page.has(b"Annots"), "slice must flatten and strip /Annots");
    let contents = slice_doc.get_page_content(page_id);
    let content_str = String::from_utf8_lossy(&contents);
    let resources = slice_doc
        .resolved(page.get(b"Resources").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let xobjects = slice_doc
        .resolved(resources.get(b"XObject").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();

    let mut drawn = Vec::new();
    for token in content_str.split_whitespace() {
        if let Some(name) = token.strip_prefix("/PrintAnnot") {
            let full_name = format!("PrintAnnot{name}");
            if let Ok(obj) = xobjects.get(full_name.as_bytes()) {
                let stream = slice_doc.resolved(obj).unwrap().as_stream().unwrap();
                drawn.push((full_name, stream.content.clone()));
            }
        }
    }
    drawn
}

fn flattened_page_content(slice_doc: &Document) -> String {
    let page_id = *slice_doc.get_pages().get(&1).expect("page 1");
    let contents = slice_doc.get_page_content(page_id);
    String::from_utf8_lossy(&contents).into_owned()
}

fn err_code(err: Box<dyn Error>) -> Option<NativeErrorCode> {
    err.downcast_ref::<NativeError>().map(|e| e.code)
}

#[test]
fn replace_delete_retain_and_append_preserve_exact_stacking_order_and_skip_old_streams() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    // Leading spacer past first-window read.
    add_spacer_stream(&mut doc, 8 * 1024);

    let bottom_ap = form_ap_stream(&mut doc, [0.0, 0.0, 100.0, 40.0], b"%BOTTOM_SQUARE_MARKER");
    // Isolate unselected old streams past Reader's 4 KiB FIRST_WINDOW_BYTES read of bottom_ap.
    add_spacer_stream(&mut doc, 8 * 1024);
    let replaced_old_ap = form_ap_stream(
        &mut doc,
        [0.0, 0.0, 120.0, 30.0],
        &b"%REPLACED_OLD_STREAM_UNREAD_SENTINEL_".repeat(256),
    );
    let deleted_old_ap = form_ap_stream(
        &mut doc,
        [0.0, 0.0, 80.0, 20.0],
        &b"%DELETED_OLD_STREAM_UNREAD_SENTINEL__".repeat(256),
    );
    add_spacer_stream(&mut doc, 8 * 1024);
    let retained_ap = form_ap_stream(&mut doc, [0.0, 0.0, 100.0, 40.0], b"%RETAINED_STAMP_MARKER");
    let top_ap = form_ap_stream(&mut doc, [0.0, 0.0, 100.0, 40.0], b"%TOP_CIRCLE_MARKER");
    // Trailing spacer past TAIL_BYTES (64 KiB) so startxref probe never overlaps old streams.
    add_spacer_stream(&mut doc, 80 * 1024);

    let bottom_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "F" => 4,
        "Rect" => vec![10.into(), 10.into(), 110.into(), 50.into()],
        "AP" => dictionary! { "N" => bottom_ap },
    });
    let replaced_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "F" => 4,
        "Rect" => vec![20.into(), 20.into(), 140.into(), 50.into()],
        "CA" => 0.5,
        "BM" => "Multiply",
        "AP" => dictionary! { "N" => replaced_old_ap },
    });
    let deleted_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "F" => 4,
        "Rect" => vec![30.into(), 30.into(), 110.into(), 50.into()],
        "AP" => dictionary! { "N" => deleted_old_ap },
    });
    let retained_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "F" => 4,
        "Rect" => vec![40.into(), 40.into(), 140.into(), 80.into()],
        "AP" => dictionary! { "N" => retained_ap },
    });
    let top_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Circle",
        "F" => 4,
        "Rect" => vec![50.into(), 50.into(), 150.into(), 90.into()],
        "AP" => dictionary! { "N" => top_ap },
    });

    let page_content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"0 0 0 rg 0 0 10 10 re f".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => page_content,
        "Resources" => dictionary! {},
        "Annots" => vec![
            Object::Reference(bottom_id),
            Object::Reference(replaced_id),
            Object::Reference(deleted_id),
            Object::Reference(retained_id),
            Object::Reference(top_id),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let replaced_old_pos =
        find_subslice(&pdf_bytes, b"%REPLACED_OLD_STREAM_UNREAD_SENTINEL_").unwrap() as u64;
    let deleted_old_pos =
        find_subslice(&pdf_bytes, b"%DELETED_OLD_STREAM_UNREAD_SENTINEL__").unwrap() as u64;

    // Two real writer documents produced by text_box_appearance.rs (both use overlapping low IDs).
    let writer_doc_0 = build_writer_pdf(&[
        (
            "box-replace",
            "Replaced Live Text",
            [200.0, 300.0, 360.0, 340.0],
        ),
        (
            "box-unused",
            "Unselected Should Not Import",
            [10.0, 10.0, 90.0, 40.0],
        ),
        (
            "box-append-1",
            "First Appended Box",
            [210.0, 400.0, 390.0, 440.0],
        ),
    ]);
    let writer_doc_1 = build_writer_pdf(&[(
        "box-append-2",
        "Second Appended Box",
        [220.0, 500.0, 410.0, 540.0],
    )]);

    let options = json!({
        "intent": "display",
        "edits": {
            "documents": [b64(&writer_doc_0), b64(&writer_doc_1)],
            "entries": [
                {
                    "action": "replace",
                    "id": format_pdf_object_ref(replaced_id),
                    "appearanceDocument": 0,
                    "appearanceIndex": 0
                },
                {
                    "action": "delete",
                    "id": format_pdf_object_ref(deleted_id)
                },
                {
                    "action": "retain",
                    "id": format_pdf_object_ref(retained_id)
                },
                {
                    "action": "append",
                    "id": "live-append-1",
                    "appearanceDocument": 0,
                    "appearanceIndex": 2
                },
                {
                    "action": "append",
                    "id": "live-append-2",
                    "appearanceDocument": 1,
                    "appearanceIndex": 0
                }
            ]
        }
    });
    let tail = serde_json::to_vec(&options).unwrap();
    let source = RecordingSource::new(&pdf_bytes);
    let sliced = read_viewer_slice(&source, pdf_bytes.len() as u64, 1, &tail).unwrap();

    // Unselected old streams (replaced and deleted) must never be read or copied into slice.
    assert!(
        !source.overlaps(replaced_old_pos, replaced_old_pos + 128),
        "must not read replaced old /AP stream bytes"
    );
    assert!(
        !source.overlaps(deleted_old_pos, deleted_old_pos + 128),
        "must not read deleted old /AP stream bytes"
    );
    assert!(find_subslice(&sliced, b"%REPLACED_OLD_STREAM_UNREAD_SENTINEL_").is_none());
    assert!(find_subslice(&sliced, b"%DELETED_OLD_STREAM_UNREAD_SENTINEL__").is_none());

    let out = Document::load_mem(&sliced).expect("valid output slice PDF");
    let drawn = flattened_xobject_draw_order(&out);
    assert_eq!(
        drawn.len(),
        6,
        "expected bottom + replaced + retained + top + append1 + append2"
    );
    assert_eq!(drawn[0].1, b"%BOTTOM_SQUARE_MARKER");
    // Replaced sits in exact slot 1 with real writer ActualText stream (not old marker).
    assert!(
        find_subslice(&drawn[1].1, b"/ActualText").is_some(),
        "slot 1 must contain writer FreeText appearance"
    );
    assert_eq!(drawn[2].1, b"%RETAINED_STAMP_MARKER");
    assert_eq!(drawn[3].1, b"%TOP_CIRCLE_MARKER");
    assert!(find_subslice(&drawn[4].1, b"/ActualText").is_some());
    assert!(find_subslice(&drawn[5].1, b"/ActualText").is_some());
    // Different writer streams in plan order (append-1 before append-2).
    assert_ne!(drawn[4].1, drawn[5].1);

    // Verify new writer rects (not stale source rect [20 20 140 50]) and no double opacity.
    let content = flattened_page_content(&out);
    assert!(
        content.contains("200 300 160 40 re W n"),
        "replaced FreeText must use new writer rect: {content}"
    );
    assert!(
        !content.contains("20 20 120 30 re W n"),
        "replaced FreeText must not keep stale source rect: {content}"
    );
    assert!(
        content.contains("210 400 180 40 re W n"),
        "append-1 must use writer rect: {content}"
    );
    assert!(
        content.contains("220 500 190 40 re W n"),
        "append-2 must use writer rect: {content}"
    );
    let pos_bottom = content.find(&format!("/{} Do", drawn[0].0)).unwrap();
    let pos_replaced = content.find(&format!("/{} Do", drawn[1].0)).unwrap();
    let pos_retained = content.find(&format!("/{} Do", drawn[2].0)).unwrap();
    let pos_top = content.find(&format!("/{} Do", drawn[3].0)).unwrap();
    let pos_append1 = content.find(&format!("/{} Do", drawn[4].0)).unwrap();
    let pos_append2 = content.find(&format!("/{} Do", drawn[5].0)).unwrap();
    assert!(pos_bottom < pos_replaced);
    assert!(pos_replaced < pos_retained);
    assert!(pos_retained < pos_top);
    assert!(pos_top < pos_append1);
    assert!(pos_append1 < pos_append2);

    // Avoid double opacity: replaced source had /CA 0.5 and /BM /Multiply,
    // so flattened page resources must not attach an outer ExtGState for it.
    let out_page = out
        .get_dictionary(*out.get_pages().get(&1).unwrap())
        .unwrap();
    let out_res = out
        .resolved(out_page.get(b"Resources").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(
        !out_res.has(b"ExtGState"),
        "modified FreeText must not inherit outer /CA or /BM causing double opacity"
    );

    // Shared font deduplication: writer_doc_0 had 2 selected boxes sharing 1 FontFile2,
    // writer_doc_1 had 1 selected box with 1 FontFile2 -> exactly 2 FontDescriptor objects.
    let font_descriptors = out
        .objects
        .values()
        .filter(|obj| obj.as_dict().is_ok_and(|dict| dict.has(b"FontFile2")))
        .count();
    assert_eq!(
        font_descriptors, 2,
        "shared fonts within one writer document must be deduplicated"
    );
}

#[test]
fn append_works_on_page_with_no_existing_annots_and_supports_annotation_id_and_intents() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"%PAGE_CONTENT_MARKER".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => page_content,
        "Resources" => dictionary! {},
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let writer_pdf = build_writer_pdf(&[
        ("a1", "Alpha", [50.0, 50.0, 150.0, 80.0]),
        ("a2", "Beta", [200.0, 50.0, 300.0, 80.0]),
    ]);

    // 1. Display appends both on a page with no /Annots.
    let tail = serde_json::to_vec(&json!({
        "intent": "display",
        "edits": {
            "documents": [b64(&writer_pdf)],
            "entries": [
                { "action": "append", "id": "new-1", "appearanceDocument": 0, "appearanceIndex": 0 },
                { "action": "append", "id": "new-2", "appearanceDocument": 0, "appearanceIndex": 1 }
            ]
        }
    }))
    .unwrap();
    let sliced = read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail).unwrap();
    let out = Document::load_mem(&sliced).unwrap();
    assert_eq!(flattened_xobject_draw_order(&out).len(), 2);

    // 2. intent: "none" suppresses all annotations including appends.
    let tail_none = serde_json::to_vec(&json!({
        "intent": "none",
        "edits": {
            "documents": [b64(&writer_pdf)],
            "entries": [
                { "action": "append", "id": "new-1", "appearanceDocument": 0, "appearanceIndex": 0 }
            ]
        }
    }))
    .unwrap();
    let sliced_none =
        read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail_none).unwrap();
    let out_none = Document::load_mem(&sliced_none).unwrap();
    let content_none = flattened_page_content(&out_none);
    assert!(content_none.contains("%PAGE_CONTENT_MARKER"));
    assert!(!content_none.contains("/PrintAnnot"));

    // 3. annotationId targeting an appended annotation isolates it and removes page /Contents.
    let tail_isolate = serde_json::to_vec(&json!({
        "intent": "display",
        "annotationId": "new-2",
        "edits": {
            "documents": [b64(&writer_pdf)],
            "entries": [
                { "action": "append", "id": "new-1", "appearanceDocument": 0, "appearanceIndex": 0 },
                { "action": "append", "id": "new-2", "appearanceDocument": 0, "appearanceIndex": 1 }
            ]
        }
    }))
    .unwrap();
    let sliced_iso = read_viewer_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        &tail_isolate,
    )
    .unwrap();
    let out_iso = Document::load_mem(&sliced_iso).unwrap();
    assert_eq!(flattened_xobject_draw_order(&out_iso).len(), 1);
    let content_iso = flattened_page_content(&out_iso);
    assert!(!content_iso.contains("%PAGE_CONTENT_MARKER"));
    assert!(content_iso.contains("200 50 100 30 re W n"));
    assert!(!content_iso.contains("50 50 100 30 re W n"));

    // 4. hiddenAnnotationIds hides appended annotation.
    let tail_hidden = serde_json::to_vec(&json!({
        "intent": "display",
        "hiddenAnnotationIds": ["new-1"],
        "edits": {
            "documents": [b64(&writer_pdf)],
            "entries": [
                { "action": "append", "id": "new-1", "appearanceDocument": 0, "appearanceIndex": 0 },
                { "action": "append", "id": "new-2", "appearanceDocument": 0, "appearanceIndex": 1 }
            ]
        }
    }))
    .unwrap();
    let sliced_hidden = read_viewer_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        &tail_hidden,
    )
    .unwrap();
    let out_hidden = Document::load_mem(&sliced_hidden).unwrap();
    assert_eq!(flattened_xobject_draw_order(&out_hidden).len(), 1);
    assert!(flattened_page_content(&out_hidden).contains("200 50 100 30 re W n"));
}

#[test]
fn respects_hidden_noview_print_flags_oc_and_avoids_writer_double_opacity() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let ocg_off = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("HiddenLayer"),
    });
    let ap_dummy = form_ap_stream(&mut doc, [0.0, 0.0, 50.0, 20.0], b"%OLD");

    // Source 1: Hidden (flag 2 | 4) -> excluded in both display and print.
    let hidden_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 6,
        "Rect" => vec![10.into(), 10.into(), 60.into(), 30.into()],
        "AP" => dictionary! { "N" => ap_dummy },
    });
    // Source 2: NoView + Print (flag 36) -> excluded in display, included in print.
    let noview_print_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 36,
        "Rect" => vec![10.into(), 40.into(), 60.into(), 60.into()],
        "AP" => dictionary! { "N" => ap_dummy },
    });
    // Source 3: Display-only (flag 0, no Print bit) -> included in display, excluded in print.
    let display_only_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 0,
        "Rect" => vec![10.into(), 70.into(), 60.into(), 90.into()],
        "AP" => dictionary! { "N" => ap_dummy },
    });
    // Source 4: OC-off layer -> excluded when OCG is OFF.
    let oc_off_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
        "OC" => ocg_off,
        "Rect" => vec![10.into(), 100.into(), 60.into(), 120.into()],
        "AP" => dictionary! { "N" => ap_dummy },
    });

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {},
        "Annots" => vec![
            Object::Reference(hidden_id),
            Object::Reference(noview_print_id),
            Object::Reference(display_only_id),
            Object::Reference(oc_off_id),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "OCGs" => vec![Object::Reference(ocg_off)],
            "D" => dictionary! {
                "BaseState" => "ON",
                "OFF" => vec![Object::Reference(ocg_off)],
            },
        },
    });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    // Custom writer PDF where annot 0 has /CA 0.4 on the dict (must not double-apply)
    // and annot 1 has NoView+Print (flag 36) and annot 2 has F=0 (display-only).
    let mut wdoc = Document::with_version("1.7");
    let wpages = wdoc.new_object_id();
    let w_ap0 = form_ap_stream(&mut wdoc, [0.0, 0.0, 80.0, 20.0], b"%WRITER_0");
    let w_ap1 = form_ap_stream(&mut wdoc, [0.0, 0.0, 80.0, 20.0], b"%WRITER_1");
    let w_ap2 = form_ap_stream(&mut wdoc, [0.0, 0.0, 80.0, 20.0], b"%WRITER_2");
    let w_a0 = wdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4, "CA" => 0.4,
        "Rect" => vec![100.into(), 100.into(), 180.into(), 120.into()],
        "AP" => dictionary! { "N" => w_ap0 },
    });
    let w_a1 = wdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 36,
        "Rect" => vec![100.into(), 140.into(), 180.into(), 160.into()],
        "AP" => dictionary! { "N" => w_ap1 },
    });
    let w_a2 = wdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 0,
        "Rect" => vec![100.into(), 180.into(), 180.into(), 200.into()],
        "AP" => dictionary! { "N" => w_ap2 },
    });
    let wpage = wdoc.add_object(dictionary! {
        "Type" => "Page", "Parent" => wpages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Annots" => vec![Object::Reference(w_a0), Object::Reference(w_a1), Object::Reference(w_a2)],
    });
    wdoc.set_object(
        wpages,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
    );
    let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
    wdoc.trailer.set("Root", wcat);
    let writer_bytes = save_pdf(&mut wdoc);

    let entries = json!([
        { "action": "replace", "id": format_pdf_object_ref(hidden_id), "appearanceDocument": 0, "appearanceIndex": 0 },
        { "action": "replace", "id": format_pdf_object_ref(noview_print_id), "appearanceDocument": 0, "appearanceIndex": 0 },
        { "action": "replace", "id": format_pdf_object_ref(display_only_id), "appearanceDocument": 0, "appearanceIndex": 0 },
        { "action": "replace", "id": format_pdf_object_ref(oc_off_id), "appearanceDocument": 0, "appearanceIndex": 0 },
        { "action": "append", "id": "append-noview-print", "appearanceDocument": 0, "appearanceIndex": 1 },
        { "action": "append", "id": "append-display-only", "appearanceDocument": 0, "appearanceIndex": 2 }
    ]);

    // Display intent: only display_only_id (replaced) and append-display-only should draw.
    let display_tail = serde_json::to_vec(&json!({
        "intent": "display",
        "edits": { "documents": [b64(&writer_bytes)], "entries": entries }
    }))
    .unwrap();
    let display_out = Document::load_mem(
        &read_viewer_slice(
            pdf_bytes.as_slice(),
            pdf_bytes.len() as u64,
            1,
            &display_tail,
        )
        .unwrap(),
    )
    .unwrap();
    let display_drawn = flattened_xobject_draw_order(&display_out);
    assert_eq!(display_drawn.len(), 2);
    assert_eq!(display_drawn[0].1, b"%WRITER_0");
    assert_eq!(display_drawn[1].1, b"%WRITER_2");
    let display_res = display_out
        .resolved(
            display_out
                .get_dictionary(*display_out.get_pages().get(&1).unwrap())
                .unwrap()
                .get(b"Resources")
                .unwrap(),
        )
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(
        !display_res.has(b"ExtGState"),
        "writer /CA must not emit outer ExtGState"
    );

    // Print intent: only noview_print_id (replaced) and append-noview-print should draw.
    let print_tail = serde_json::to_vec(&json!({
        "intent": "print",
        "edits": { "documents": [b64(&writer_bytes)], "entries": entries }
    }))
    .unwrap();
    let print_out = Document::load_mem(
        &read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &print_tail).unwrap(),
    )
    .unwrap();
    let print_drawn = flattened_xobject_draw_order(&print_out);
    assert_eq!(print_drawn.len(), 2);
    assert_eq!(print_drawn[0].1, b"%WRITER_0");
    assert_eq!(print_drawn[1].1, b"%WRITER_1");
}

#[test]
fn sanitizes_writer_scripts_metadata_filespecs_and_rejects_external_or_multipage_writer_pdfs() {
    // Source PDF with one FreeText annotation.
    let mut sdoc = Document::with_version("1.7");
    let spages = sdoc.new_object_id();
    let sap = form_ap_stream(&mut sdoc, [0.0, 0.0, 100.0, 30.0], b"%SRC_AP");
    let sannot = sdoc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
        "Rect" => vec![10.into(), 10.into(), 110.into(), 40.into()],
        "AP" => dictionary! { "N" => sap },
    });
    let spage = sdoc.add_object(dictionary! {
        "Type" => "Page", "Parent" => spages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Annots" => vec![Object::Reference(sannot)],
    });
    sdoc.set_object(
        spages,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(spage)], "Count" => 1 },
    );
    let scat = sdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => spages });
    sdoc.trailer.set("Root", scat);
    let source_bytes = save_pdf(&mut sdoc);
    let src_id = format_pdf_object_ref(sannot);

    // 1. Writer PDF with scripts, metadata, filespec, backlink to page/annot, and unselected annot.
    {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let wpage = wdoc.new_object_id();
        let js_action = wdoc.add_object(dictionary! {
            "Type" => "Action",
            "S" => "JavaScript",
            "JS" => Object::string_literal("EVIL_JS_PAYLOAD"),
        });
        let untyped_js = wdoc.add_object(dictionary! {
            "S" => "JavaScript",
            "JS" => Object::string_literal("EVIL_UNTYPED_JS"),
        });
        let metadata = wdoc.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            b"EVIL_METADATA_PAYLOAD".to_vec(),
        ));
        let filespec = wdoc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("EVIL_EXTERNAL_FILE.pdf"),
        });
        let w_ap = wdoc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "FormType" => 1,
                "BBox" => vec![0.into(), 0.into(), 100.into(), 30.into()],
                "Metadata" => metadata,
                "AA" => dictionary! { "O" => js_action },
                "Resources" => dictionary! {
                    "Properties" => dictionary! {
                        "BadAction" => js_action,
                        "BadUntyped" => untyped_js,
                        "BadFilespec" => filespec,
                        "BadPage" => wpage,
                        "BadInline" => dictionary! { "S" => "JavaScript", "JS" => Object::string_literal("EVIL_INLINE_JS") },
                    },
                    "UnexpectedCategory" => js_action,
                },
            },
            b"%CLEAN_WRITER_STREAM".to_vec(),
        ));
        let unselected_ap = form_ap_stream(
            &mut wdoc,
            [0.0, 0.0, 50.0, 20.0],
            b"UNSELECTED_ANNOT_PAYLOAD",
        );
        let w_a0 = wdoc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![30.into(), 30.into(), 130.into(), 60.into()],
            "AP" => dictionary! { "N" => w_ap },
        });
        let w_a1 = wdoc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![40.into(), 40.into(), 90.into(), 60.into()],
            "AP" => dictionary! { "N" => unselected_ap },
        });
        wdoc.set_object(
            wpage,
            dictionary! {
                "Type" => "Page", "Parent" => wpages,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Annots" => vec![Object::Reference(w_a0), Object::Reference(w_a1)],
            },
        );
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
        );
        let wcat = wdoc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => wpages,
            "OpenAction" => js_action,
            "Metadata" => metadata,
        });
        wdoc.trailer.set("Root", wcat);
        let wbytes = save_pdf(&mut wdoc);

        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": {
                "documents": [b64(&wbytes)],
                "entries": [
                    { "action": "replace", "id": src_id, "appearanceDocument": 0, "appearanceIndex": 0 }
                ]
            }
        }))
        .unwrap();
        let sliced =
            read_viewer_slice(source_bytes.as_slice(), source_bytes.len() as u64, 1, &tail)
                .unwrap();
        for forbidden in [
            b"EVIL_JS_PAYLOAD".as_slice(),
            b"EVIL_UNTYPED_JS",
            b"EVIL_INLINE_JS",
            b"EVIL_METADATA_PAYLOAD",
            b"EVIL_EXTERNAL_FILE.pdf",
            b"UNSELECTED_ANNOT_PAYLOAD",
        ] {
            assert!(
                find_subslice(&sliced, forbidden).is_none(),
                "sanitized slice must not contain {:?}",
                String::from_utf8_lossy(forbidden)
            );
        }
        let out = Document::load_mem(&sliced).unwrap();
        let drawn = flattened_xobject_draw_order(&out);
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[0].1, b"%CLEAN_WRITER_STREAM");
    }

    // 2. External /F stream on writer /AP /N -> rejected.
    {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let ext_ap = wdoc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()],
                "F" => Object::string_literal("external.bin"),
            },
            Vec::new(),
        ));
        let w_a0 = wdoc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
            "AP" => dictionary! { "N" => ext_ap },
        });
        let wpage = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(w_a0)],
        });
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
        );
        let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
        wdoc.trailer.set("Root", wcat);
        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": {
                "documents": [b64(&save_pdf(&mut wdoc))],
                "entries": [{ "action": "replace", "id": src_id, "appearanceDocument": 0, "appearanceIndex": 0 }]
            }
        }))
        .unwrap();
        assert_eq!(
            err_code(
                read_viewer_slice(source_bytes.as_slice(), source_bytes.len() as u64, 1, &tail)
                    .unwrap_err()
            ),
            Some(NativeErrorCode::InvalidRequest)
        );
    }

    // 3. External /Ref reference XObject on writer /AP /N -> rejected.
    {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let ref_ap = wdoc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()],
                "Ref" => dictionary! { "F" => Object::string_literal("other.pdf"), "Page" => 0 },
            },
            b"q Q".to_vec(),
        ));
        let w_a0 = wdoc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
            "AP" => dictionary! { "N" => ref_ap },
        });
        let wpage = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(w_a0)],
        });
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
        );
        let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
        wdoc.trailer.set("Root", wcat);
        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": {
                "documents": [b64(&save_pdf(&mut wdoc))],
                "entries": [{ "action": "replace", "id": src_id, "appearanceDocument": 0, "appearanceIndex": 0 }]
            }
        }))
        .unwrap();
        assert_eq!(
            err_code(
                read_viewer_slice(source_bytes.as_slice(), source_bytes.len() as u64, 1, &tail)
                    .unwrap_err()
            ),
            Some(NativeErrorCode::InvalidRequest)
        );
    }

    // 4. Crypt-filtered writer stream -> Encrypted.
    {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let crypt_ap = wdoc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()],
                "Filter" => "Crypt",
            },
            b"abc".to_vec(),
        ));
        let w_a0 = wdoc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
            "AP" => dictionary! { "N" => crypt_ap },
        });
        let wpage = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(w_a0)],
        });
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
        );
        let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
        wdoc.trailer.set("Root", wcat);
        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": {
                "documents": [b64(&save_pdf(&mut wdoc))],
                "entries": [{ "action": "replace", "id": src_id, "appearanceDocument": 0, "appearanceIndex": 0 }]
            }
        }))
        .unwrap();
        assert_eq!(
            err_code(
                read_viewer_slice(source_bytes.as_slice(), source_bytes.len() as u64, 1, &tail)
                    .unwrap_err()
            ),
            Some(NativeErrorCode::Encrypted)
        );
    }

    // 5. Multi-page writer PDF -> rejected.
    {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let p1 = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        let p2 = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(p1), Object::Reference(p2)], "Count" => 2 },
        );
        let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
        wdoc.trailer.set("Root", wcat);
        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": { "documents": [b64(&save_pdf(&mut wdoc))], "entries": [] }
        }))
        .unwrap();
        assert_eq!(
            err_code(
                read_viewer_slice(source_bytes.as_slice(), source_bytes.len() as u64, 1, &tail)
                    .unwrap_err()
            ),
            Some(NativeErrorCode::InvalidRequest)
        );
    }
}

#[test]
fn rejects_malformed_plans_stale_ids_wrong_subtype_and_size_or_count_limits() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let ap_ft = form_ap_stream(&mut doc, [0.0, 0.0, 80.0, 20.0], b"%FT");
    let ap_sq = form_ap_stream(&mut doc, [0.0, 0.0, 80.0, 20.0], b"%SQ");
    let ft_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
        "Rect" => vec![10.into(), 10.into(), 90.into(), 30.into()],
        "AP" => dictionary! { "N" => ap_ft },
    });
    let sq_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => vec![10.into(), 40.into(), 90.into(), 60.into()],
        "AP" => dictionary! { "N" => ap_sq },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Annots" => vec![Object::Reference(ft_id), Object::Reference(sq_id)],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let ft_ref = format_pdf_object_ref(ft_id);
    let sq_ref = format_pdf_object_ref(sq_id);
    let writer_b64 = b64(&build_writer_pdf(&[(
        "k1",
        "Valid",
        [10.0, 10.0, 100.0, 40.0],
    )]));

    let run = |val: serde_json::Value| {
        let tail = serde_json::to_vec(&val).unwrap();
        read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail)
    };

    // 1. Duplicate entry IDs (same or different actions).
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": {
                    "documents": [],
                    "entries": [
                        { "action": "retain", "id": ft_ref },
                        { "action": "delete", "id": ft_ref }
                    ]
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 2. Absent source ID (stale placement) for retain, delete, replace.
    for entry in [
        json!({ "action": "retain", "id": "999R" }),
        json!({ "action": "delete", "id": "999R" }),
        json!({ "action": "replace", "id": "999R", "appearanceDocument": 0, "appearanceIndex": 0 }),
    ] {
        assert_eq!(
            err_code(
                run(json!({
                    "intent": "display",
                    "edits": { "documents": [writer_b64], "entries": [entry] }
                }))
                .unwrap_err()
            ),
            Some(NativeErrorCode::InvalidRequest)
        );
    }

    // 3. Append colliding with existing source ID.
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": {
                    "documents": [writer_b64],
                    "entries": [
                        { "action": "append", "id": ft_ref, "appearanceDocument": 0, "appearanceIndex": 0 }
                    ]
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 4. Replace targeting non-FreeText source (even when hidden by hiddenAnnotationIds).
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "hiddenAnnotationIds": [sq_ref],
                "edits": {
                    "documents": [writer_b64],
                    "entries": [
                        { "action": "replace", "id": sq_ref, "appearanceDocument": 0, "appearanceIndex": 0 }
                    ]
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 5. Out-of-bounds appearanceDocument and appearanceIndex.
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": {
                    "documents": [writer_b64],
                    "entries": [
                        { "action": "replace", "id": ft_ref, "appearanceDocument": 1, "appearanceIndex": 0 }
                    ]
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": {
                    "documents": [writer_b64],
                    "entries": [
                        { "action": "replace", "id": ft_ref, "appearanceDocument": 0, "appearanceIndex": 5 }
                    ]
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 6. Unknown/extra wire JSON fields rejected (e.g. appearanceDocument on delete).
    assert!(run(json!({
        "intent": "display",
        "edits": {
            "documents": [],
            "entries": [
                { "action": "delete", "id": ft_ref, "appearanceDocument": 0 }
            ]
        }
    }))
    .is_err());

    // 7. Invalid base64 rejected.
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": ["!!!not-base64!!!"], "entries": [] }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 8. Empty or oversized entry ID rejected.
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": [], "entries": [{ "action": "delete", "id": "" }] }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": [], "entries": [{ "action": "delete", "id": "x".repeat(129) }] }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::InvalidRequest)
    );

    // 9. No-edits tail > 4 MiB still rejected with TooLarge.
    let mut padded_no_edits = br#"{"intent":"display"}"#.to_vec();
    padded_no_edits.resize(edits::MAX_ORDINARY_TAIL_BYTES + 1, b' ');
    assert_eq!(
        err_code(
            read_viewer_slice(
                pdf_bytes.as_slice(),
                pdf_bytes.len() as u64,
                1,
                &padded_no_edits,
            )
            .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );

    // 10. With edits, tail > 4 MiB (<= 96 MiB) is accepted; > 96 MiB rejected with TooLarge.
    let mut padded_with_edits =
        br#"{"intent":"display","edits":{"documents":[],"entries":[]}}"#.to_vec();
    padded_with_edits.resize(edits::MAX_ORDINARY_TAIL_BYTES + 1024, b' ');
    assert!(read_viewer_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        &padded_with_edits,
    )
    .is_ok());

    let mut huge_tail = vec![b' '; edits::MAX_EDITS_TAIL_BYTES + 1];
    huge_tail[..2].copy_from_slice(b"{}");
    assert_eq!(
        err_code(
            read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &huge_tail)
                .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );

    // 11. Too many documents (> MAX_EDIT_DOCUMENTS) -> TooLarge.
    let too_many_docs: Vec<&str> = vec![""; edits::MAX_EDIT_DOCUMENTS + 1];
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": too_many_docs, "entries": [] }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );

    // 12. Too many entries (> 16384) -> TooLarge.
    let too_many_entries: Vec<serde_json::Value> = (0..=edits::MAX_EDIT_ENTRIES)
        .map(|i| json!({ "action": "delete", "id": format!("id-{i}") }))
        .collect();
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": [], "entries": too_many_entries }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );

    // 13. Single decoded document > 16 MiB -> TooLarge.
    let over_16mib = b64(&vec![0u8; edits::MAX_EDIT_DOCUMENT_BYTES + 1]);
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": { "documents": [over_16mib], "entries": [] }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );

    // 14. Aggregate decoded documents > 64 MiB (5 x 13 MiB = 65 MiB, tail ~87 MiB <= 96 MiB) -> TooLarge.
    let chunk_13mib = b64(&vec![0u8; 13 * 1024 * 1024]);
    assert_eq!(
        err_code(
            run(json!({
                "intent": "display",
                "edits": {
                    "documents": [
                        chunk_13mib.clone(),
                        chunk_13mib.clone(),
                        chunk_13mib.clone(),
                        chunk_13mib.clone(),
                        chunk_13mib
                    ],
                    "entries": []
                }
            }))
            .unwrap_err()
        ),
        Some(NativeErrorCode::TooLarge)
    );
}

#[test]
fn handles_inline_freetext_annotation_id_replace_delete_and_malformed_writer_annots() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let ap_inline = form_ap_stream(&mut doc, [0.0, 0.0, 60.0, 20.0], b"%OLD_INLINE");
    let ap_del = form_ap_stream(&mut doc, [0.0, 0.0, 60.0, 20.0], b"%OLD_DEL");
    let del_id = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
        "Rect" => vec![10.into(), 50.into(), 70.into(), 70.into()],
        "AP" => dictionary! { "N" => ap_del },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Annots" => vec![
            Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
                "Rect" => vec![10.into(), 10.into(), 70.into(), 30.into()],
                "AP" => dictionary! { "N" => ap_inline },
            }),
            Object::Reference(del_id),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);
    let del_ref = format_pdf_object_ref(del_id);

    let writer_b64 = b64(&build_writer_pdf(&[(
        "inline-box",
        "Inline Live",
        [120.0, 120.0, 240.0, 150.0],
    )]));

    // 1. annotationId targeting replaced inline_1_0 emits only that replaced annotation.
    let tail_replace = serde_json::to_vec(&json!({
        "intent": "display",
        "annotationId": "inline_1_0",
        "edits": {
            "documents": [writer_b64],
            "entries": [
                { "action": "replace", "id": "inline_1_0", "appearanceDocument": 0, "appearanceIndex": 0 },
                { "action": "delete", "id": del_ref }
            ]
        }
    }))
    .unwrap();
    let out = Document::load_mem(
        &read_viewer_slice(
            pdf_bytes.as_slice(),
            pdf_bytes.len() as u64,
            1,
            &tail_replace,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(flattened_xobject_draw_order(&out).len(), 1);
    assert!(flattened_page_content(&out).contains("120 120 120 30 re W n"));

    // 2. annotationId targeting deleted annotation emits empty page.
    let tail_del = serde_json::to_vec(&json!({
        "intent": "display",
        "annotationId": del_ref,
        "edits": {
            "documents": [],
            "entries": [{ "action": "delete", "id": del_ref }]
        }
    }))
    .unwrap();
    let out_del = Document::load_mem(
        &read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail_del).unwrap(),
    )
    .unwrap();
    assert!(!flattened_page_content(&out_del).contains("/PrintAnnot"));

    // 3. Writer annotation with non-FreeText subtype -> rejected.
    let make_bad_writer = |annot: Dictionary, encrypt: bool| -> Vec<u8> {
        let mut wdoc = Document::with_version("1.7");
        let wpages = wdoc.new_object_id();
        let wa = wdoc.add_object(annot);
        let wpage = wdoc.add_object(dictionary! {
            "Type" => "Page", "Parent" => wpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(wa)],
        });
        wdoc.set_object(
            wpages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(wpage)], "Count" => 1 },
        );
        let wcat = wdoc.add_object(dictionary! { "Type" => "Catalog", "Pages" => wpages });
        wdoc.trailer.set("Root", wcat);
        if encrypt {
            let enc = wdoc.add_object(dictionary! { "Filter" => "Standard", "V" => 2 });
            wdoc.trailer.set("Encrypt", enc);
        }
        save_pdf(&mut wdoc)
    };

    // Non-FreeText writer annotation
    let bad_sub = make_bad_writer(
        dictionary! {
            "Type" => "Annot", "Subtype" => "Square", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        },
        false,
    );
    // Missing /AP on writer FreeText
    let missing_ap = make_bad_writer(
        dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        },
        false,
    );
    // Degenerate /Rect on writer FreeText
    let bad_rect = make_bad_writer(
        dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![10.into(), 10.into(), 10.into(), 20.into()],
        },
        false,
    );
    // Encrypted writer PDF
    let encrypted_writer = make_bad_writer(
        dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        },
        true,
    );

    for (wbytes, expected_code) in [
        (bad_sub, NativeErrorCode::InvalidRequest),
        (missing_ap, NativeErrorCode::InvalidRequest),
        (bad_rect, NativeErrorCode::InvalidRequest),
        (encrypted_writer, NativeErrorCode::Encrypted),
    ] {
        let tail = serde_json::to_vec(&json!({
            "intent": "display",
            "edits": {
                "documents": [b64(&wbytes)],
                "entries": [
                    { "action": "replace", "id": "inline_1_0", "appearanceDocument": 0, "appearanceIndex": 0 }
                ]
            }
        }))
        .unwrap();
        assert_eq!(
            err_code(
                read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail)
                    .unwrap_err()
            ),
            Some(expected_code)
        );
    }
}

#[test]
fn allows_more_than_256_distinct_edit_appearance_documents_on_one_page() {
    let mut base = Document::with_version("1.7");
    let pages_id = base.new_object_id();
    let page_id = base.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    base.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = base.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    base.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut base);

    let count = 300usize;
    let mut documents = Vec::with_capacity(count);
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let y = 10.0 + (i % 50) as f64 * 14.0;
        let x = 10.0 + (i / 50) as f64 * 90.0;
        let writer = build_writer_pdf(&[(
            &format!("box-{i}"),
            &format!("Item {i}"),
            [x, y, x + 80.0, y + 12.0],
        )]);
        documents.push(b64(&writer));
        entries.push(json!({
            "action": "append",
            "id": format!("new-{i}"),
            "appearanceDocument": i,
            "appearanceIndex": 0,
        }));
    }
    let tail = serde_json::to_vec(&json!({
        "intent": "display",
        "edits": { "documents": documents, "entries": entries }
    }))
    .unwrap();
    let slice = read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail).unwrap();
    let out = Document::load_mem(&slice).unwrap();
    assert_eq!(flattened_xobject_draw_order(&out).len(), count);
}

#[test]
fn allows_aggregate_edit_appearances_above_32_mib_up_to_64_mib() {
    let mut base = Document::with_version("1.7");
    let pages_id = base.new_object_id();
    let page_id = base.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    base.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
    );
    let catalog_id = base.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    base.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut base);

    // Pad one valid writer PDF to 12 MiB with whitespace before `xref`; 3 copies
    // total 36 MiB (> old 32 MiB ceiling, <= new 64 MiB ceiling).
    let raw_writer = build_writer_pdf(&[("pad-box", "Large Edit", [20.0, 20.0, 180.0, 50.0])]);
    let xref_pos = raw_writer
        .windows(5)
        .rposition(|window| window == b"xref\n")
        .unwrap();
    let startxref_pos = raw_writer
        .windows(10)
        .rposition(|window| window == b"startxref\n")
        .unwrap();
    let pad_len = 12 * 1024 * 1024usize;
    let new_xref_offset = xref_pos + pad_len;
    let mut padded_writer = Vec::with_capacity(raw_writer.len() + pad_len + 32);
    padded_writer.extend_from_slice(&raw_writer[..xref_pos]);
    padded_writer.resize(xref_pos + pad_len, b' ');
    padded_writer.extend_from_slice(&raw_writer[xref_pos..startxref_pos]);
    padded_writer.extend_from_slice(format!("startxref\n{new_xref_offset}\n%%EOF\n").as_bytes());
    assert!(padded_writer.len() > 12 * 1024 * 1024);
    assert!(padded_writer.len() < edits::MAX_EDIT_DOCUMENT_BYTES);

    let doc_b64 = b64(&padded_writer);
    let tail = serde_json::to_vec(&json!({
        "intent": "display",
        "edits": {
            "documents": [doc_b64.clone(), doc_b64.clone(), doc_b64],
            "entries": [
                { "action": "append", "id": "big-0", "appearanceDocument": 0, "appearanceIndex": 0 },
                { "action": "append", "id": "big-1", "appearanceDocument": 1, "appearanceIndex": 0 },
                { "action": "append", "id": "big-2", "appearanceDocument": 2, "appearanceIndex": 0 }
            ]
        }
    }))
    .unwrap();
    let slice = read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, &tail).unwrap();
    let out = Document::load_mem(&slice).unwrap();
    assert_eq!(flattened_xobject_draw_order(&out).len(), 3);
}
