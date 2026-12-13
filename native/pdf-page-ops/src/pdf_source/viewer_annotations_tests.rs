use super::{
    blocked_link_label, unsupported, AnnotationIntent, BoundedByteSource,
    MAX_LINK_TEXT_RANGE_BYTES, MAX_RANGE_BYTES,
};
use crate::pdf_source::viewer::{read_viewer_data, ViewerIndexes, ViewerSourceSession};
use crate::pdf_source::{ByteSource, ObjectHeaders, RangeCacheSource, FIRST_WINDOW_BYTES};
use crate::types::Result;
use crate::viewer_text::MAX_OUTPUT_JSON_BYTES;
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde_json::{json, Value};
use std::io;

/// Match production: apply the budget only to the annotation read.
fn read_annotations_inner<S: ByteSource + ?Sized>(
    source: &BoundedByteSource<'_, S>,
    len: u64,
    page_number: u32,
    intent: AnnotationIntent,
    include_link_text: bool,
    start_index: Option<usize>,
    link_text_range_budget: u64,
) -> Result<Value> {
    let mut indexes = ViewerIndexes::new(source.inner, len)?;
    indexes.ensure(source.inner, len, ObjectHeaders::Viewer)?;
    super::read_annotations_inner(
        source,
        len,
        &mut indexes,
        page_number,
        intent,
        include_link_text,
        start_index,
        link_text_range_budget,
    )
}
use lopdf::{dictionary, Stream};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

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

    fn total_bytes_read(&self) -> u64 {
        self.reads.borrow().iter().map(|(_, len)| *len).sum()
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        assert!(start < end);
        self.reads.borrow().iter().any(|&(r_start, r_len)| {
            let r_end = r_start.saturating_add(r_len);
            r_start < end && r_end > start
        })
    }
}

impl ByteSource for RecordingSource<'_> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, buffer.len() as u64));
        self.bytes.read_at(offset, buffer)
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl io::Write) -> io::Result<()> {
        self.reads.borrow_mut().push((offset, len));
        self.bytes.copy_range(offset, len, output)
    }
}

fn fixture_path(rel: &str) -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let direct = manifest_dir.join("../../tests/fixtures").join(rel);
    if direct.exists() {
        return direct;
    }
    for ancestor in manifest_dir.ancestors() {
        let candidate = ancestor.join("tests/fixtures").join(rel);
        if candidate.exists() {
            return candidate;
        }
    }
    direct
}

fn read_annotations<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    intent: &str,
    include_link_text: bool,
) -> Result<Value> {
    let mut session = ViewerSourceSession::request(source, len)?;
    super::read_annotations(
        &session.source,
        len,
        &mut session.indexes,
        page_number,
        intent,
        include_link_text,
        None,
    )
}

fn read_fixture_annotations(rel: &str, page_number: u32, intent: &str) -> Value {
    let path = fixture_path(rel);
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read {path:?}: {err}"));
    read_annotations(
        bytes.as_slice(),
        bytes.len() as u64,
        page_number,
        intent,
        false,
    )
    .unwrap_or_else(|err| panic!("read_annotations failed for {rel}: {err}"))
}

fn read_fixture_annotations_with_link_text(rel: &str, page_number: u32, intent: &str) -> Value {
    let path = fixture_path(rel);
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read {path:?}: {err}"));
    read_annotations(
        bytes.as_slice(),
        bytes.len() as u64,
        page_number,
        intent,
        true,
    )
    .unwrap_or_else(|err| panic!("read_annotations failed for {rel}: {err}"))
}

fn save_doc(doc: &mut Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic PDF");
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn build_single_page_pdf(
    annots: Vec<Object>,
    extra_objects: Vec<(ObjectId, Object)>,
    catalog_extra: Option<Dictionary>,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    for (id, obj) in extra_objects {
        doc.objects.insert(id, obj);
    }
    let pages_id = (2, 0);
    let page_id = (3, 0);
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    };
    if !annots.is_empty() {
        page_dict.set("Annots", Object::Array(annots));
    }
    doc.objects.insert(page_id, Object::Dictionary(page_dict));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    if let Some(extra) = catalog_extra {
        for (k, v) in extra {
            catalog.set(k, v);
        }
    }
    doc.objects.insert((1, 0), Object::Dictionary(catalog));
    doc.trailer.set("Root", (1, 0));
    doc.max_id = doc.objects.keys().map(|(n, _)| *n).max().unwrap_or(3);
    save_doc(&mut doc)
}

#[test]
fn real_interop_fixture_extracts_links_markups_compact_ids_and_borders() {
    let result = read_fixture_annotations(
        "electron/interop/synthetic-annotation-interoperability.pdf",
        1,
        "display",
    );
    assert_eq!(result["kind"], "annotations");
    let annots = result["annotations"].as_array().expect("annotations array");
    assert!(
        annots.len() >= 8,
        "expected rich interop annotations, got {}",
        annots.len()
    );

    // Every indirect annotation uses compact PDF.js ref format without trailing 0.
    for annot in annots {
        let id = annot["id"].as_str().expect("id string");
        assert!(id.ends_with('R'), "gen-0 id must omit 0: {id}");
        assert_eq!(annot["hasOwnCanvas"], false);
    }

    let link = annots
        .iter()
        .find(|a| a["subtype"] == "Link")
        .expect("Link annotation");
    assert_eq!(link["annotationType"], 2);
    assert_eq!(link["url"], "https://example.com/evb-interop-corpus");
    assert_eq!(link["rect"], json!([390.0, 680.0, 540.0, 705.0]));
    assert_eq!(link["borderStyle"]["width"], 1.0);
    assert_eq!(link["hasAppearance"], false);

    let highlight = annots
        .iter()
        .find(|a| a["subtype"] == "Highlight")
        .expect("Highlight annotation");
    assert_eq!(highlight["annotationType"], 9);
    assert_eq!(highlight["hasAppearance"], true);
    assert_eq!(
        highlight["quadPoints"],
        json!([72.0, 544.0, 252.0, 544.0, 72.0, 520.0, 252.0, 520.0])
    );
    assert_eq!(
        highlight["contentsObj"]["str"],
        "Editable interoperability highlight"
    );
    assert_eq!(highlight["contentsObj"]["dir"], "ltr");

    let square = annots
        .iter()
        .find(|a| a["subtype"] == "Square")
        .expect("Square annotation");
    assert_eq!(square["annotationType"], 5);
    assert_eq!(square["borderStyle"]["width"], 2.0);
    assert_eq!(square["hasAppearance"], true);

    let note = annots
        .iter()
        .find(|a| a["subtype"] == "Text" && a["contentsObj"]["str"] == "Native text note")
        .expect("Text annotation");
    assert_eq!(note["annotationType"], 1);
    assert_eq!(note["titleObj"]["str"], "Interop author");
    assert_eq!(note["noRotate"], true);

    // Also verify stock pdfjs save fixture parses cleanly.
    let saved = read_fixture_annotations(
        "electron/interop/stock-pdfjs-save-of-synthetic.pdf",
        1,
        "display",
    );
    assert_eq!(saved["kind"], "annotations");
    let saved_link = saved["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["subtype"] == "Link")
        .expect("saved Link");
    assert_eq!(saved_link["url"], "https://example.com/evb-interop-corpus");
}

#[test]
fn real_widget_and_restricted_markup_fixtures_extract_expected_metadata() {
    let forms = read_fixture_annotations("electron/pdf-preservation/forms.pdf", 1, "display");
    assert_eq!(forms["kind"], "annotations");
    let widgets = forms["annotations"].as_array().unwrap();
    assert!(!widgets.is_empty());
    let first = &widgets[0];
    assert_eq!(first["subtype"], "Widget");
    assert_eq!(first["annotationType"], 20);
    assert_eq!(first["fieldType"], "Tx");
    assert_eq!(first["fieldName"], "retained");
    assert_eq!(first["hasAppearance"], true);
    assert_eq!(
        first["defaultAppearanceData"]["fontColor"],
        json!([0, 0, 0])
    );

    let shared =
        read_fixture_annotations("electron/pdf-preservation/shared-field.pdf", 1, "display");
    assert_eq!(shared["kind"], "annotations");
    let shared_widget = &shared["annotations"].as_array().unwrap()[0];
    assert_eq!(shared_widget["subtype"], "Widget");
    assert_eq!(shared_widget["fieldType"], "Tx");
    assert_eq!(shared_widget["fieldName"], "shared");

    let signed = read_fixture_annotations("electron/pdf-preservation/signed.pdf", 1, "display");
    assert_eq!(signed["kind"], "annotations");
    let sig_widget = signed["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["fieldType"] == "Sig")
        .expect("Sig widget");
    assert_eq!(sig_widget["annotationType"], 20);

    let restricted =
        read_fixture_annotations("electron/restricted-markup/Highlight-132.pdf", 1, "display");
    assert_eq!(restricted["kind"], "annotations");
    let hl = &restricted["annotations"].as_array().unwrap()[0];
    assert_eq!(hl["subtype"], "Highlight");
    assert_eq!(hl["annotationType"], 9);
    assert_eq!(hl["annotationFlags"], 132);
    assert_eq!(hl["contentsObj"]["str"], "Locked note");
    assert_eq!(hl["titleObj"]["str"], "Public reviewer");

    let hebrew = read_fixture_annotations("electron/semtext/short-hebrew.pdf", 1, "display");
    assert_eq!(hebrew["kind"], "annotations");
    let rtl_annot = hebrew["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["contentsObj"]["dir"] == "rtl");
    assert!(rtl_annot.is_some(), "expected RTL direction on Hebrew note");
}

#[test]
fn encrypted_fixture_returns_encrypted_error() {
    let path = fixture_path("pdf-raster/encrypted.pdf");
    let bytes = std::fs::read(&path).expect("read encrypted fixture");
    let err = read_annotations(bytes.as_slice(), bytes.len() as u64, 1, "display", false)
        .expect_err("encrypted PDF must be rejected");
    assert!(
        err.to_string().contains("decrypted") || err.to_string().contains("Encrypted"),
        "unexpected error: {err}"
    );
}

#[test]
fn links_destinations_actions_and_url_safety() {
    let dest_page = (3, 0);
    let safe_uri = (
        10,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 700.into(), 150.into(), 720.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("  HTTPS://Example.com:443/docs?a=1#top  "),
                "NewWindow" => true,
            },
        },
    );
    let relative_uri = (
        11,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 670.into(), 150.into(), 690.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("guide/page.html"),
            },
        },
    );
    let mailto_uri = (
        12,
        2, // Non-zero generation must be preserved as "12R2".
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 640.into(), 150.into(), 660.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("MAILTO:reader@example.com"),
            },
        },
    );
    let explicit_dest = (
        13,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 610.into(), 150.into(), 630.into()],
            "Dest" => vec![dest_page.into(), Object::Name(b"XYZ".to_vec()), 10.into(), 700.into(), Object::Real(1.5)],
        },
    );
    let goto_named_dest = (
        14,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 580.into(), 150.into(), 600.into()],
            "A" => dictionary! {
                "S" => "GoTo",
                "D" => Object::string_literal("chapter-2"),
            },
        },
    );
    let safe_named_action = (
        15,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 550.into(), 150.into(), 570.into()],
            "A" => dictionary! {
                "S" => "Named",
                "N" => "NextPage",
            },
        },
    );
    let ocg_action = (
        16,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 520.into(), 150.into(), 540.into()],
            "OC" => (25, 0),
            "A" => dictionary! {
                "S" => "SetOCGState",
                "State" => vec![Object::Name(b"Toggle".to_vec()), (25, 0).into()],
                "PreserveRB" => true,
            },
        },
    );
    let js_url = (
        17,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 490.into(), 150.into(), 510.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("javascript:alert(1)"),
            },
        },
    );
    let file_url = (
        18,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 460.into(), 150.into(), 480.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("file:///etc/passwd"),
            },
        },
    );
    let js_action = (
        19,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 430.into(), 150.into(), 450.into()],
            "A" => dictionary! {
                "S" => "JavaScript",
                "JS" => Object::string_literal("app.alert(1)"),
            },
        },
    );
    let launch_action = (
        20,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 400.into(), 150.into(), 420.into()],
            "A" => dictionary! {
                "S" => "Launch",
                "F" => Object::string_literal("/bin/sh"),
            },
        },
    );
    let unsafe_named = (
        21,
        0,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 370.into(), 150.into(), 390.into()],
            "A" => dictionary! {
                "S" => "Named",
                "N" => "Print",
            },
        },
    );

    let all = vec![
        safe_uri,
        relative_uri,
        mailto_uri,
        explicit_dest,
        goto_named_dest,
        safe_named_action,
        ocg_action,
        js_url,
        file_url,
        js_action,
        launch_action,
        unsafe_named,
    ];
    let annot_refs: Vec<Object> = all
        .iter()
        .map(|(n, g, _)| Object::Reference((*n, *g)))
        .collect();
    let extras: Vec<(ObjectId, Object)> = all
        .into_iter()
        .map(|(n, g, d)| ((n, g), Object::Dictionary(d)))
        .collect();
    let catalog_extra = Some(dictionary! {
        "URI" => dictionary! {
            "Base" => Object::string_literal("https://example.com/root/index.html"),
        }
    });

    let pdf = build_single_page_pdf(annot_refs, extras, catalog_extra);
    let result = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display", false).unwrap();
    assert_eq!(result["kind"], "annotations");
    let annots = result["annotations"].as_array().unwrap();
    assert_eq!(annots.len(), 12);

    assert_eq!(annots[0]["id"], "10R");
    assert_eq!(annots[0]["url"], "https://Example.com:443/docs?a=1#top");
    assert_eq!(annots[0]["newWindow"], true);

    assert_eq!(annots[1]["id"], "11R");
    assert_eq!(annots[1]["url"], "https://example.com/root/guide/page.html");

    assert_eq!(annots[2]["id"], "12R2");
    assert_eq!(annots[2]["url"], "mailto:reader@example.com");

    assert_eq!(annots[3]["id"], "13R");
    assert_eq!(
        annots[3]["dest"],
        json!([{"num": 3, "gen": 0}, {"name": "XYZ"}, 10, 700, 1.5])
    );

    assert_eq!(annots[4]["id"], "14R");
    assert_eq!(annots[4]["dest"], "chapter-2");

    assert_eq!(annots[5]["id"], "15R");
    assert_eq!(annots[5]["action"], "NextPage");

    assert_eq!(annots[6]["id"], "16R");
    assert_eq!(annots[6]["oc"], "25R");
    assert_eq!(
        annots[6]["setOCGState"],
        json!({"state": ["Toggle", "25R"], "preserveRB": true})
    );

    // Unsafe URLs and unsafe actions are completely neutralized.
    for blocked in &annots[7..12] {
        assert!(
            blocked.get("url").is_none(),
            "blocked url leaked: {blocked}"
        );
        assert!(blocked.get("blockedUrlLabel").is_none());
        assert!(
            blocked.get("action").is_none(),
            "blocked action leaked: {blocked}"
        );
        assert!(
            blocked.get("dest").is_none(),
            "blocked dest leaked: {blocked}"
        );
    }
}

#[test]
fn intents_flags_colors_borders_widgets_and_file_attachments() {
    let ap_state_subdict = (
        (30, 0),
        Object::Dictionary(dictionary! {
            "Yes" => (31, 0),
            "Off" => (32, 0),
        }),
    );
    let checkbox_stream_yes = (
        (31, 0),
        Object::Stream(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()]},
            b"CHECKBOX_AP_YES_MARKER".to_vec(),
        )),
    );
    let checkbox_stream_off = (
        (32, 0),
        Object::Stream(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()]},
            b"CHECKBOX_AP_OFF_MARKER".to_vec(),
        )),
    );
    let parent_field = (
        (33, 0),
        Object::Dictionary(dictionary! {
            "FT" => "Ch",
            "T" => Object::string_literal("form"),
            "Ff" => (1 << 17) | (1 << 1), // Combo | Required
            "Opt" => vec![
                Object::Array(vec![Object::string_literal("US"), Object::string_literal("United States")]),
                Object::string_literal("GB"),
            ],
            "V" => Object::string_literal("GB"),
            "DA" => Object::string_literal("/Helv 12 Tf 0.2 0.4 0.6 rg"),
        }),
    );
    let embedded_stream = (
        (34, 0),
        Object::Stream(Stream::new(
            dictionary! {},
            b"EMBEDDED_FILE_SECRET_BYTES".to_vec(),
        )),
    );
    let filespec = (
        (35, 0),
        Object::Dictionary(dictionary! {
            "Type" => "Filespec",
            "UF" => Object::string_literal("report.csv"),
            "EF" => dictionary! { "F" => (34, 0) },
        }),
    );

    let hidden_annot = (
        (10, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Link",
            "F" => 2, // HIDDEN
            "Rect" => vec![10.into(), 10.into(), 50.into(), 30.into()],
            "Dest" => Object::string_literal("hidden-target"),
        }),
    );
    let noview_print_annot = (
        (11, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Square",
            "F" => 32 | 4, // NOVIEW | PRINT
            "Rect" => vec![60.into(), 10.into(), 100.into(), 50.into()],
            "C" => vec![Object::Real(0.0), Object::Real(1.0), Object::Real(1.0), Object::Real(0.0)], // CMYK red
            "BS" => dictionary! { "W" => 2, "S" => "D", "D" => vec![4.into(), 2.into()] },
            "Border" => vec![3.into(), 5.into(), 1.into()],
        }),
    );
    let checkbox_widget = (
        (12, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Widget",
            "FT" => "Btn",
            "T" => Object::string_literal("agree"),
            "TU" => Object::string_literal("Agree to terms"),
            "V" => "Yes",
            "F" => 4,
            "Rect" => vec![10.into(), 100.into(), 30.into(), 120.into()],
            "AP" => dictionary! { "N" => (30, 0) },
            "MK" => dictionary! { "R" => 90, "BC" => vec![0.into()], "BG" => vec![1.into()] },
        }),
    );
    let choice_widget = (
        (13, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Widget",
            "Parent" => (33, 0),
            "T" => Object::string_literal("country"),
            "F" => 4,
            "Rect" => vec![40.into(), 100.into(), 160.into(), 120.into()],
        }),
    );
    let push_widget = (
        (14, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Widget",
            "FT" => "Btn",
            "Ff" => (1 << 16), // PushButton
            "T" => Object::string_literal("goCover"),
            "F" => 4,
            "Rect" => vec![170.into(), 100.into(), 240.into(), 120.into()],
            "A" => dictionary! { "S" => "GoTo", "D" => Object::string_literal("cover") },
        }),
    );
    let file_attach = (
        (15, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "FileAttachment",
            "Name" => "Paperclip",
            "F" => 4,
            "Rect" => vec![250.into(), 100.into(), 274.into(), 124.into()],
            "FS" => (35, 0),
        }),
    );
    let watermark = (
        (16, 0),
        Object::Dictionary(dictionary! {
            "Subtype" => "Watermark",
            "F" => 4,
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        }),
    );

    let pdf = build_single_page_pdf(
        vec![
            (10, 0).into(),
            (11, 0).into(),
            (12, 0).into(),
            (13, 0).into(),
            (14, 0).into(),
            (15, 0).into(),
            (16, 0).into(),
        ],
        vec![
            ap_state_subdict,
            checkbox_stream_yes,
            checkbox_stream_off,
            parent_field,
            embedded_stream,
            filespec,
            hidden_annot,
            noview_print_annot,
            checkbox_widget,
            choice_widget,
            push_widget,
            file_attach,
            watermark,
        ],
        None,
    );

    // Display skips HIDDEN (10R) and NOVIEW (11R).
    let display = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display", false).unwrap();
    let display_list = display["annotations"].as_array().unwrap();
    assert_eq!(display_list.len(), 5);
    assert_eq!(display_list[0]["id"], "12R");
    assert_eq!(display_list[0]["checkBox"], true);
    assert_eq!(display_list[0]["exportValue"], "Yes");
    assert_eq!(display_list[0]["fieldValue"], "Yes");
    assert_eq!(display_list[0]["alternativeText"], "Agree to terms");
    assert_eq!(display_list[0]["rotation"], 90);
    assert_eq!(display_list[0]["borderColor"], json!([0, 0, 0]));
    assert_eq!(display_list[0]["backgroundColor"], json!([255, 255, 255]));
    assert_eq!(display_list[0]["hasAppearance"], true);

    assert_eq!(display_list[1]["id"], "13R");
    assert_eq!(display_list[1]["fieldType"], "Ch");
    assert_eq!(display_list[1]["fieldName"], "form.country");
    assert_eq!(display_list[1]["combo"], true);
    assert_eq!(display_list[1]["required"], true);
    assert_eq!(display_list[1]["fieldValue"], "GB");
    assert_eq!(
        display_list[1]["options"],
        json!([
            {"exportValue": "US", "displayValue": "United States"},
            {"exportValue": "GB", "displayValue": "GB"}
        ])
    );
    assert_eq!(display_list[1]["defaultAppearanceData"]["fontName"], "Helv");
    assert_eq!(display_list[1]["defaultAppearanceData"]["fontSize"], 12.0);
    assert_eq!(
        display_list[1]["defaultAppearanceData"]["fontColor"],
        json!([51, 102, 153])
    );

    assert_eq!(display_list[2]["id"], "14R");
    assert_eq!(display_list[2]["pushButton"], true);
    assert_eq!(display_list[2]["dest"], "cover");

    assert_eq!(display_list[3]["id"], "15R");
    assert_eq!(display_list[3]["annotationType"], 17);
    assert_eq!(display_list[3]["name"], "Paperclip");
    assert_eq!(display_list[3]["file"]["filename"], "report.csv");

    assert_eq!(display_list[4]["id"], "16R");
    assert_eq!(display_list[4]["noHTML"], true);
    assert!(display_list[4].get("annotationType").is_none());

    // Print includes NOVIEW|PRINT (11R) and skips HIDDEN (10R).
    let print = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "print", false).unwrap();
    let print_list = print["annotations"].as_array().unwrap();
    assert_eq!(print_list.len(), 6);
    assert_eq!(print_list[0]["id"], "11R");
    assert_eq!(print_list[0]["color"], json!([255, 0, 0]));
    assert_eq!(print_list[0]["borderStyle"]["style"], 2);
    assert_eq!(print_list[0]["borderStyle"]["width"], 2.0);
    assert_eq!(print_list[0]["borderStyle"]["dashArray"], json!([4.0, 2.0]));
    assert_eq!(print_list[0]["borderStyle"]["horizontalCornerRadius"], 3.0);
    assert_eq!(print_list[0]["borderStyle"]["verticalCornerRadius"], 5.0);

    // Any includes HIDDEN (10R) with hidden: true.
    let any = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "any", false).unwrap();
    let any_list = any["annotations"].as_array().unwrap();
    assert_eq!(any_list.len(), 7);
    assert_eq!(any_list[0]["id"], "10R");
    assert_eq!(any_list[0]["hidden"], true);

    // Unknown intent returns unsupported.
    let unknown = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "invalid", false).unwrap();
    assert_eq!(unknown, json!({"kind": "unsupported"}));
}

#[test]
fn range_isolation_never_reads_page_contents_ap_binaries_ef_binaries_or_other_pages() {
    let mut doc = Document::with_version("1.7");
    let page1_content_payload = vec![b'C'; 180_000];
    let ap_binary_payload = vec![b'A'; 180_000];
    let ef_binary_payload = vec![b'E'; 180_000];
    let page2_content_payload = vec![b'P'; 180_000];

    let p1_content_id = (10, 0);
    let ap_stream_id = (11, 0);
    let ef_stream_id = (12, 0);
    let fs_dict_id = (13, 0);
    let p1_annot_id = (14, 0);
    let p1_file_annot_id = (15, 0);
    let p2_content_id = (20, 0);
    let p2_annot_id = (21, 0);

    // Keep each payload outside the fixed lookahead for the preceding page
    // or link dictionary. Check the *entire* stream below, including byte 0.
    for id in [(9, 0), (19, 0)] {
        doc.objects.insert(
            id,
            Object::Stream(Stream::new(dictionary! {}, vec![0; 8192])),
        );
    }
    doc.objects.insert(
        p1_content_id,
        Object::Stream(Stream::new(dictionary! {}, page1_content_payload.clone())),
    );
    doc.objects.insert(
        ap_stream_id,
        Object::Stream(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()]},
            ap_binary_payload.clone(),
        )),
    );
    doc.objects.insert(
        ef_stream_id,
        Object::Stream(Stream::new(dictionary! {}, ef_binary_payload.clone())),
    );
    doc.objects.insert(
        fs_dict_id,
        Object::Dictionary(dictionary! {
            "Type" => "Filespec",
            "UF" => Object::string_literal("huge.bin"),
            "EF" => dictionary! { "F" => ef_stream_id },
        }),
    );
    doc.objects.insert(
        p1_annot_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![10.into(), 700.into(), 110.into(), 720.into()],
            "AP" => dictionary! { "N" => ap_stream_id },
            "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/isolated") },
        }),
    );
    doc.objects.insert(
        p1_file_annot_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FileAttachment",
            "Rect" => vec![120.into(), 700.into(), 144.into(), 724.into()],
            "FS" => fs_dict_id,
        }),
    );
    doc.objects.insert(
        p2_content_id,
        Object::Stream(Stream::new(dictionary! {}, page2_content_payload.clone())),
    );
    doc.objects.insert(
        p2_annot_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![10.into(), 10.into(), 90.into(), 30.into()],
            "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/page2") },
        }),
    );
    // Pad before xref so the 64 KiB startxref tail window does not overlap page 2's objects.
    let tail_pad_id = (22, 0);
    doc.objects.insert(
        tail_pad_id,
        Object::Stream(Stream::new(dictionary! {}, vec![b'Z'; 70_000])),
    );

    let pages_id = (2, 0);
    let page1_id = (3, 0);
    let page2_id = (4, 0);
    doc.objects.insert(
        page1_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p1_content_id,
            "Annots" => vec![p1_annot_id.into(), p1_file_annot_id.into()],
        }),
    );
    doc.objects.insert(
        page2_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p2_content_id,
            "Annots" => vec![p2_annot_id.into()],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
        }),
    );
    doc.objects.insert(
        (1, 0),
        Object::Dictionary(dictionary! { "Type" => "Catalog", "Pages" => pages_id }),
    );
    doc.trailer.set("Root", (1, 0));
    doc.max_id = 22;

    let pdf = save_doc(&mut doc);
    let p1_start = find_subslice(&pdf, &page1_content_payload).unwrap() as u64;
    let ap_start = find_subslice(&pdf, &ap_binary_payload).unwrap() as u64;
    let ef_start = find_subslice(&pdf, &ef_binary_payload).unwrap() as u64;
    let p2_start = find_subslice(&pdf, &page2_content_payload).unwrap() as u64;
    let p2_url = b"https://example.com/page2";
    let p2_url_start = find_subslice(&pdf, p2_url).unwrap() as u64;

    let recording = RecordingSource::new(&pdf);
    let result = read_annotations(&recording, pdf.len() as u64, 1, "display", false).unwrap();
    assert_eq!(result["kind"], "annotations");
    let annots = result["annotations"].as_array().unwrap();
    assert_eq!(annots.len(), 2);
    assert_eq!(annots[0]["hasAppearance"], true);
    assert_eq!(annots[0]["url"], "https://example.com/isolated");
    assert_eq!(annots[1]["file"]["filename"], "huge.bin");

    // Verify none of the large stream payloads or page 2 annotations were fetched.
    assert!(
        !recording.overlaps(p1_start, p1_start + page1_content_payload.len() as u64),
        "must not read page 1 /Contents binary"
    );
    assert!(
        !recording.overlaps(ap_start, ap_start + ap_binary_payload.len() as u64),
        "must not read /AP /N binary"
    );
    assert!(
        !recording.overlaps(ef_start, ef_start + ef_binary_payload.len() as u64),
        "must not read /EF embedded file binary"
    );
    assert!(
        !recording.overlaps(p2_start, p2_start + page2_content_payload.len() as u64),
        "must not read page 2 /Contents binary"
    );
    assert!(
        !recording.overlaps(p2_url_start, p2_url_start + p2_url.len() as u64),
        "must not read page 2 annotation dictionary"
    );
    assert!(
        recording.total_bytes_read() < 128 * 1024,
        "expected tiny sparse read, got {} bytes",
        recording.total_bytes_read()
    );
}

#[test]
fn malformed_and_over_budget_inputs_fail_closed_to_unsupported() {
    // 1. Missing /Subtype
    let missing_subtype = build_single_page_pdf(
        vec![(10, 0).into()],
        vec![(
            (10, 0),
            Object::Dictionary(dictionary! {
                "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            }),
        )],
        None,
    );
    assert_eq!(
        read_annotations(
            missing_subtype.as_slice(),
            missing_subtype.len() as u64,
            1,
            "display",
            false,
        )
        .unwrap(),
        json!({"kind": "unsupported"})
    );

    // 2. Invalid /Rect length
    let bad_rect = build_single_page_pdf(
        vec![(10, 0).into()],
        vec![(
            (10, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![0.into(), 0.into()],
            }),
        )],
        None,
    );
    assert_eq!(
        read_annotations(
            bad_rect.as_slice(),
            bad_rect.len() as u64,
            1,
            "display",
            false,
        )
        .unwrap(),
        json!({"kind": "unsupported"})
    );

    // 3. Exceeds 1 MiB output JSON ceiling (40 annotations * 40 KiB Contents = ~1.6 MiB)
    let large_text = "x".repeat(40_000);
    let mut annot_refs = Vec::new();
    let mut extras = Vec::new();
    for idx in 0..40_u32 {
        let id = (10 + idx, 0);
        annot_refs.push(Object::Reference(id));
        extras.push((
            id,
            Object::Dictionary(dictionary! {
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "Contents" => Object::string_literal(large_text.as_bytes()),
            }),
        ));
    }
    let over_output = build_single_page_pdf(annot_refs, extras, None);
    assert_eq!(
        read_annotations(
            over_output.as_slice(),
            over_output.len() as u64,
            1,
            "display",
            false,
        )
        .unwrap(),
        json!({"kind": "unsupported"})
    );

    // 4. Inline (direct) annotation dictionary receives deterministic inline id
    let inline_pdf = build_single_page_pdf(
        vec![Object::Dictionary(dictionary! {
            "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
            "Dest" => Object::string_literal("inline-dest"),
        })],
        vec![],
        None,
    );
    let inline_res = read_annotations(
        inline_pdf.as_slice(),
        inline_pdf.len() as u64,
        1,
        "display",
        false,
    )
    .unwrap();
    assert_eq!(inline_res["kind"], "annotations");
    assert_eq!(inline_res["annotations"][0]["id"], "inline_1_0");
    assert_eq!(inline_res["annotations"][0]["dest"], "inline-dest");

    // 5. Duplicate indirect reference in /Annots is deduplicated cleanly
    let dup_pdf = build_single_page_pdf(
        vec![(10, 0).into(), (10, 0).into()],
        vec![(
            (10, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![10.into(), 10.into(), 80.into(), 30.into()],
                "Dest" => Object::string_literal("once"),
            }),
        )],
        None,
    );
    let dup_res = read_annotations(
        dup_pdf.as_slice(),
        dup_pdf.len() as u64,
        1,
        "display",
        false,
    )
    .unwrap();
    assert_eq!(dup_res["annotations"].as_array().unwrap().len(), 1);
    assert_eq!(dup_res["annotations"][0]["id"], "10R");

    // 6. Direct range-budget check using BoundedByteSource with a small cap
    let capped = BoundedByteSource::new(dup_pdf.as_slice(), 32);
    let capped_res = match read_annotations_inner(
        &capped,
        dup_pdf.len() as u64,
        1,
        AnnotationIntent::Display,
        false,
        None,
        MAX_LINK_TEXT_RANGE_BYTES,
    ) {
        Ok(v) => v,
        Err(_) if capped.exceeded.get() => unsupported(),
        Err(e) => panic!("unexpected non-budget error: {e}"),
    };
    assert!(capped.exceeded.get());
    assert_eq!(capped_res, json!({"kind": "unsupported"}));
}

fn helvetica_font_dict() -> Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }
}

fn build_text_and_annots_pdf(
    content: &[u8],
    annots: Vec<Object>,
    crop_box: Option<[f64; 4]>,
    extra_objects: Vec<(ObjectId, Object)>,
    extra_resources: Option<Dictionary>,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = (2, 0);
    let page_id = (3, 0);
    let font_id = (4, 0);
    let content_id = (5, 0);

    doc.objects
        .insert(font_id, Object::Dictionary(helvetica_font_dict()));
    doc.objects.insert(
        content_id,
        Object::Stream(Stream::new(dictionary! {}, content.to_vec())),
    );
    for (id, obj) in extra_objects {
        doc.objects.insert(id, obj);
    }

    let mut resources = dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    };
    if let Some(extra) = extra_resources {
        for (k, v) in extra {
            resources.set(k, v);
        }
    }

    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources,
        "Contents" => content_id,
    };
    if let Some([x0, y0, x1, y1]) = crop_box {
        page_dict.set(
            "CropBox",
            vec![
                (x0 as f32).into(),
                (y0 as f32).into(),
                (x1 as f32).into(),
                (y1 as f32).into(),
            ],
        );
    }
    if !annots.is_empty() {
        page_dict.set("Annots", Object::Array(annots));
    }

    doc.objects.insert(page_id, Object::Dictionary(page_dict));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    doc.objects.insert(
        (1, 0),
        Object::Dictionary(dictionary! { "Type" => "Catalog", "Pages" => pages_id }),
    );
    doc.trailer.set("Root", (1, 0));
    doc.max_id = doc.objects.keys().map(|(n, _)| *n).max().unwrap_or(5);
    save_doc(&mut doc)
}

#[test]
fn link_captions_match_document_startup_ui_repro_and_opt_in_query_contract() {
    let mut doc = Document::with_version("1.7");
    let pages_id = (2, 0);
    let page1_id = (3, 0);
    let page2_id = (4, 0);
    let font_id = (5, 0);
    let p1_content_id = (6, 0);
    let p1_link_id = (7, 0);
    let p2_content_id = (8, 0);
    let p2_link_id = (9, 0);
    let p2_blocked_id = (10, 0);

    doc.objects
        .insert(font_id, Object::Dictionary(helvetica_font_dict()));
    doc.objects.insert(
        p1_content_id,
        Object::Stream(Stream::new(
            dictionary! {},
            b"BT /F1 18 Tf 72 700 Td (Open privacy policy) Tj ET".to_vec(),
        )),
    );
    doc.objects.insert(
        p1_link_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 694.into(), 260.into(), 722.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("http://127.0.0.1:3000/privacy-policy"),
            },
        }),
    );
    doc.objects.insert(
        p2_content_id,
        Object::Stream(Stream::new(
            dictionary! {},
            b"BT /F1 18 Tf 72 700 Td (Second page with unlabeled and blocked URIs) Tj ET".to_vec(),
        )),
    );
    doc.objects.insert(
        p2_link_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 580.into(), 260.into(), 610.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("http://127.0.0.1:3000/privacy-policy"),
            },
        }),
    );
    doc.objects.insert(
        p2_blocked_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 520.into(), 260.into(), 550.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("ftp://example.com/disallowed"),
            },
        }),
    );

    let resources = dictionary! { "Font" => dictionary! { "F1" => font_id } };
    doc.objects.insert(
        page1_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources.clone(),
            "Contents" => p1_content_id,
            "Annots" => vec![p1_link_id.into()],
        }),
    );
    doc.objects.insert(
        page2_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources,
            "Contents" => p2_content_id,
            "Annots" => vec![p2_link_id.into(), p2_blocked_id.into()],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
        }),
    );
    doc.objects.insert(
        (1, 0),
        Object::Dictionary(dictionary! { "Type" => "Catalog", "Pages" => pages_id }),
    );
    doc.trailer.set("Root", (1, 0));
    doc.max_id = 10;
    let pdf = save_doc(&mut doc);

    // 1. Plain Query::Annotations (includeLinkText omitted) stays sparse and omits overlaidText.
    let plain_bytes = read_viewer_data(
        pdf.as_slice(),
        pdf.len() as u64,
        br#"{"kind":"annotations","pageNumber":1,"intent":"display"}"#,
    )
    .unwrap();
    let plain: Value = serde_json::from_slice(&plain_bytes).unwrap();
    assert_eq!(plain["kind"], "annotations");
    assert!(plain["annotations"][0].get("overlaidText").is_none());

    // 2. Opt-in display query returns overlaidText matching visible glyphs inside /Rect.
    let opt_in_bytes = read_viewer_data(
        pdf.as_slice(),
        pdf.len() as u64,
        br#"{"kind":"annotations","pageNumber":1,"intent":"display","includeLinkText":true}"#,
    )
    .unwrap();
    let opt_in: Value = serde_json::from_slice(&opt_in_bytes).unwrap();
    assert_eq!(
        opt_in["annotations"][0]["overlaidText"],
        "Open privacy policy"
    );

    // 3. Page 2: off-text actionable link gets no caption; blocked ftp link gets no url or caption.
    let page2_bytes = read_viewer_data(
        pdf.as_slice(),
        pdf.len() as u64,
        br#"{"kind":"annotations","pageNumber":2,"intent":"display","includeLinkText":true}"#,
    )
    .unwrap();
    let page2: Value = serde_json::from_slice(&page2_bytes).unwrap();
    let p2_annots = page2["annotations"].as_array().unwrap();
    assert_eq!(p2_annots.len(), 2);
    assert_eq!(p2_annots[0]["url"], "http://127.0.0.1:3000/privacy-policy");
    assert!(p2_annots[0].get("overlaidText").is_none());
    assert!(p2_annots[1].get("url").is_none());
    assert_eq!(
        p2_annots[1]["blockedUrlLabel"],
        "ftp://example.com/disallowed"
    );
    assert!(p2_annots[1].get("overlaidText").is_none());

    // 4. Print intent does not compute overlaidText even if includeLinkText is true.
    let print_bytes = read_viewer_data(
        pdf.as_slice(),
        pdf.len() as u64,
        br#"{"kind":"annotations","pageNumber":1,"intent":"print","includeLinkText":true}"#,
    )
    .unwrap();
    let print: Value = serde_json::from_slice(&print_bytes).unwrap();
    assert!(print["annotations"].as_array().unwrap().is_empty());
}

#[test]
fn link_captions_match_pdfjs_oracle_on_real_interop_fixtures() {
    for rel in [
        "electron/interop/synthetic-annotation-interoperability.pdf",
        "electron/interop/stock-pdfjs-save-of-synthetic.pdf",
    ] {
        let plain = read_fixture_annotations(rel, 1, "display");
        let plain_link = plain["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["subtype"] == "Link")
            .expect("plain Link");
        assert!(plain_link.get("overlaidText").is_none());

        let with_text = read_fixture_annotations_with_link_text(rel, 1, "display");
        let annots = with_text["annotations"].as_array().unwrap();
        let link = annots
            .iter()
            .find(|a| a["subtype"] == "Link")
            .expect("Link with overlaidText");
        assert_eq!(link["overlaidText"], "es.", "fixture {rel}");
        assert_eq!(link["overlaidTextClipped"], true, "fixture {rel}");
        // Non-link annotations (e.g., Highlight) do not get link captions.
        for non_link in annots.iter().filter(|a| a["subtype"] != "Link") {
            assert!(non_link.get("overlaidText").is_none());
        }
    }
}

#[test]
fn link_captions_support_multi_quad_rotated_sheared_partial_gaps_cropbox_and_destinations() {
    let content = concat!(
        // A) Two-line text for multi-quad link (both PDF.js order and PDF spec BL/BR/TR/TL order)
        "BT /F1 14 Tf 72 700 Td (Prefix click here) Tj ET\n",
        "BT /F1 14 Tf 72 680 Td (for details suffix) Tj ET\n",
        // B) Partial word + multi-space gap + TJ gap
        "BT /F1 14 Tf 72 620 Td (Hello   World  End) Tj ET\n",
        "BT /F1 14 Tf 72 580 Td [(Alpha) -450 (Beta)] TJ ET\n",
        // C) Outside CropBox (y = 770 > 750)
        "BT /F1 14 Tf 72 770 Td (Hidden outside crop) Tj ET\n",
        // D) 90-degree CCW rotated text at (100, 300)
        "BT /F1 14 Tf 0 1 -1 0 100 300 Tm (Rotated ninety) Tj ET\n",
        // E) Sheared text via CTM at (200, 400)
        "q 1 0.25 0.25 1 200 400 cm BT /F1 14 Tf 0 0 Td (Sheared link) Tj ET Q\n",
        // F) Scaled CTM (0.1x) with 140pt font at (350, 300)
        "q 0.1 0 0 0.1 350 300 cm BT /F1 140 Tf 0 0 Td (Scaled link) Tj ET Q\n",
        // G) Form XObject text at (72, 200)
        "q 1 0 0 1 72 200 cm /Fm1 Do Q\n",
    );

    let form_id = (30, 0);
    let form_stream = Object::Stream(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 40.into()],
        },
        b"BT /F1 14 Tf 0 10 Td (Inside form link) Tj ET".to_vec(),
    ));

    let annots = vec![
        // 0: Multi-quad (PDF.js TL/TR/BL/BR order)
        Object::Reference((10, 0)),
        // 1: Multi-quad (PDF spec BL/BR/TR/TL vertex order) + GoTo destination
        Object::Reference((11, 0)),
        // 2: Out-of-rect QuadPoints falls back to Rect (matching PDF.js getQuadPoints)
        Object::Reference((12, 0)),
        // 3: Partial word + multi-space gap
        Object::Reference((13, 0)),
        // 4: TJ kerning gap + Named action
        Object::Reference((14, 0)),
        // 5: Outside CropBox (must be skipped)
        Object::Reference((15, 0)),
        // 6: Rotated 90 deg CCW (wide rect)
        Object::Reference((16, 0)),
        // 7: Rotated 90 deg CCW (tight rect hugging baseline at x=100)
        Object::Reference((17, 0)),
        // 8: Sheared text
        Object::Reference((18, 0)),
        // 9: Scaled CTM text + SetOCGState action
        Object::Reference((19, 0)),
        // 10: Form XObject link
        Object::Reference((20, 0)),
    ];

    let extras = vec![
        (form_id, form_stream),
        (
            (10, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 675.into(), 185.into(), 715.into()],
                "QuadPoints" => vec![
                    110.into(), 715.into(), 180.into(), 715.into(),
                    110.into(), 695.into(), 180.into(), 695.into(),
                    70.into(), 695.into(), 142.into(), 695.into(),
                    70.into(), 675.into(), 142.into(), 675.into(),
                ],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/mq") },
            }),
        ),
        (
            (11, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 675.into(), 185.into(), 715.into()],
                // BL, BR, TR, TL vertex order
                "QuadPoints" => vec![
                    110.into(), 695.into(), 180.into(), 695.into(),
                    180.into(), 715.into(), 110.into(), 715.into(),
                    70.into(), 675.into(), 142.into(), 675.into(),
                    142.into(), 695.into(), 70.into(), 695.into(),
                ],
                "Dest" => Object::string_literal("chapter-2"),
            }),
        ),
        (
            (12, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 695.into(), 185.into(), 715.into()],
                // Quad extends outside Rect -> falls back to Rect
                "QuadPoints" => vec![
                    50.into(), 715.into(), 185.into(), 715.into(),
                    50.into(), 695.into(), 185.into(), 695.into(),
                ],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/fallback") },
            }),
        ),
        (
            (13, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![93.into(), 615.into(), 145.into(), 635.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/partial") },
            }),
        ),
        (
            (14, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 575.into(), 160.into(), 595.into()],
                "A" => dictionary! { "S" => "Named", "N" => "NextPage" },
            }),
        ),
        (
            (15, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 765.into(), 250.into(), 785.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/cropped") },
            }),
        ),
        (
            (16, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![85.into(), 295.into(), 115.into(), 410.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/rot90") },
            }),
        ),
        (
            (17, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![85.into(), 295.into(), 102.into(), 410.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/rot90-tight") },
            }),
        ),
        (
            (18, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![195.into(), 395.into(), 290.into(), 435.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/sheared") },
            }),
        ),
        (
            (19, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![348.into(), 295.into(), 430.into(), 320.into()],
                "A" => dictionary! {
                    "S" => "SetOCGState",
                    "State" => vec![Object::Name(b"Toggle".to_vec()), Object::Reference((99, 0))],
                },
            }),
        ),
        (
            (20, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Link",
                "Rect" => vec![70.into(), 205.into(), 190.into(), 225.into()],
                "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.com/form") },
            }),
        ),
    ];

    let pdf = build_text_and_annots_pdf(
        content.as_bytes(),
        annots,
        Some([50.0, 50.0, 550.0, 750.0]),
        extras,
        Some(dictionary! { "XObject" => dictionary! { "Fm1" => form_id } }),
    );
    let res = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display", true).unwrap();
    let list = res["annotations"].as_array().unwrap();
    assert_eq!(list.len(), 11);

    assert_eq!(list[0]["overlaidText"], "click here\nfor details s");
    assert_eq!(list[1]["overlaidText"], "click here\nfor details s");
    assert_eq!(list[2]["overlaidText"], "Prefix click here");
    assert_eq!(list[3]["overlaidText"], "lo Worl");
    assert_eq!(list[3]["overlaidTextClipped"], true);
    assert!(list[2].get("overlaidTextClipped").is_none());
    assert_eq!(list[4]["overlaidText"], "Alpha Beta");
    assert!(list[5].get("overlaidText").is_none());
    assert_eq!(list[6]["overlaidText"], "Rotated ninety");
    assert_eq!(list[7]["overlaidText"], "Rotated ninety");
    assert_eq!(list[8]["overlaidText"], "Sheared link");
    assert_eq!(list[9]["overlaidText"], "Scaled link");
    assert_eq!(list[10]["overlaidText"], "Inside form link");
}

#[test]
fn link_captions_support_vertical_writing_mode_text() {
    let mut doc = Document::with_version("1.7");
    let pages_id = (2, 0);
    let page_id = (3, 0);
    let font_id = (4, 0);
    let cid_font_id = (5, 0);
    let to_unicode_id = (6, 0);
    let content_id = (7, 0);
    let link_id = (8, 0);

    let cmap = concat!(
        "/CIDInit /ProcSet findresource begin\n",
        "12 dict begin\n",
        "begincmap\n",
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        "2 beginbfchar\n<0001> <65E5>\n<0002> <672C>\nendbfchar\n",
        "endcmap\nend\nend\n",
    );
    doc.objects.insert(
        to_unicode_id,
        Object::Stream(Stream::new(dictionary! {}, cmap.as_bytes().to_vec())),
    );
    doc.objects.insert(
        cid_font_id,
        Object::Dictionary(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "VerticalTest",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "DW2" => vec![880.into(), (-1000).into()],
        }),
    );
    doc.objects.insert(
        font_id,
        Object::Dictionary(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "VerticalTest-Identity-V",
            "Encoding" => "Identity-V",
            "DescendantFonts" => vec![cid_font_id.into()],
            "ToUnicode" => to_unicode_id,
        }),
    );
    doc.objects.insert(
        content_id,
        Object::Stream(Stream::new(
            dictionary! {},
            b"BT /F1 20 Tf 300 700 Td <00010002> Tj ET".to_vec(),
        )),
    );
    doc.objects.insert(
        link_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![285.into(), 655.into(), 315.into(), 705.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("https://example.com/vertical"),
            },
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
            "Annots" => vec![link_id.into()],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    doc.objects.insert(
        (1, 0),
        Object::Dictionary(dictionary! { "Type" => "Catalog", "Pages" => pages_id }),
    );
    doc.trailer.set("Root", (1, 0));
    doc.max_id = 8;

    let pdf = save_doc(&mut doc);
    let res = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display", true).unwrap();
    assert_eq!(res["annotations"][0]["overlaidText"], "日本");
}

#[test]
fn link_caption_failures_and_budgets_are_nonfatal_to_annotation_parsing() {
    let link_annot = || {
        Object::Dictionary(dictionary! {
            "Subtype" => "Link",
            "Rect" => vec![70.into(), 690.into(), 260.into(), 720.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("https://example.com/resilient"),
            },
        })
    };

    // 1. Malformed content stream operator -> annotations still succeed without overlaidText.
    let bad_ops = build_text_and_annots_pdf(
        b"BT /F1 14 Tf 72 700 Td (Valid) Tj BOGUS_OP ET",
        vec![link_annot()],
        None,
        vec![],
        None,
    );
    let res_bad_ops =
        read_annotations(bad_ops.as_slice(), bad_ops.len() as u64, 1, "display", true).unwrap();
    assert_eq!(res_bad_ops["kind"], "annotations");
    assert_eq!(
        res_bad_ops["annotations"][0]["url"],
        "https://example.com/resilient"
    );
    assert!(res_bad_ops["annotations"][0].get("overlaidText").is_none());

    // 2. Missing font resource referenced by Tf -> non-fatal no caption.
    let missing_font = build_text_and_annots_pdf(
        b"BT /MissingFont 14 Tf 72 700 Td (No font) Tj ET",
        vec![link_annot()],
        None,
        vec![],
        None,
    );
    let res_missing = read_annotations(
        missing_font.as_slice(),
        missing_font.len() as u64,
        1,
        "display",
        true,
    )
    .unwrap();
    assert_eq!(res_missing["kind"], "annotations");
    assert_eq!(
        res_missing["annotations"][0]["url"],
        "https://example.com/resilient"
    );
    assert!(res_missing["annotations"][0].get("overlaidText").is_none());

    // 3. Tight Phase 2 link-text range budget -> non-fatal fallback returning annotations intact.
    let valid_pdf = build_text_and_annots_pdf(
        b"BT /F1 18 Tf 72 700 Td (Open privacy policy) Tj ET",
        vec![link_annot()],
        None,
        vec![],
        None,
    );
    let bounded = BoundedByteSource::new(valid_pdf.as_slice(), MAX_RANGE_BYTES);
    let res_tight_phase2 = read_annotations_inner(
        &bounded,
        valid_pdf.len() as u64,
        1,
        AnnotationIntent::Display,
        true,
        None,
        16, // Too small to read /Contents and /Resources in Phase 2
    )
    .unwrap();
    assert!(!bounded.exceeded.get());
    assert_eq!(res_tight_phase2["kind"], "annotations");
    assert_eq!(
        res_tight_phase2["annotations"][0]["url"],
        "https://example.com/resilient"
    );
    assert!(res_tight_phase2["annotations"][0]
        .get("overlaidText")
        .is_none());
}

#[test]
fn link_captions_stay_sparse_and_never_read_unrelated_images_ap_ef_or_other_pages() {
    let mut doc = Document::with_version("1.7");
    let ap_binary_payload = vec![b'A'; 180_000];
    let ef_binary_payload = vec![b'E'; 180_000];
    let image_binary_payload = vec![b'I'; 180_000];
    let smask_binary_payload = vec![b'M'; 180_000];
    let page2_content_payload = vec![b'P'; 180_000];

    let font_id = (5, 0);
    let p1_content_id = (10, 0);
    let p1_image_id = (11, 0);
    let p1_smask_id = (12, 0);
    let p1_ap_id = (13, 0);
    let p1_ef_id = (14, 0);
    let p1_filespec_id = (15, 0);
    let p1_link_id = (16, 0);
    let p1_file_annot_id = (17, 0);
    let p2_content_id = (20, 0);
    let p2_blocked_link_id = (21, 0);

    for id in [(9, 0), (19, 0)] {
        doc.objects.insert(
            id,
            Object::Stream(Stream::new(dictionary! {}, vec![0; 8192])),
        );
    }
    doc.objects
        .insert(font_id, Object::Dictionary(helvetica_font_dict()));
    doc.objects.insert(
        p1_content_id,
        Object::Stream(Stream::new(
            dictionary! {},
            b"q 100 0 0 100 0 0 cm /Im1 Do Q BT /F1 18 Tf 72 700 Td (Sparse link) Tj ET".to_vec(),
        )),
    );
    doc.objects.insert(
        p1_smask_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 100,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            smask_binary_payload.clone(),
        )),
    );
    doc.objects.insert(
        p1_image_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 100,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "SMask" => p1_smask_id,
            },
            image_binary_payload.clone(),
        )),
    );
    doc.objects.insert(
        p1_ap_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            },
            ap_binary_payload.clone(),
        )),
    );
    doc.objects.insert(
        p1_ef_id,
        Object::Stream(Stream::new(dictionary! {}, ef_binary_payload.clone())),
    );
    doc.objects.insert(
        p1_filespec_id,
        Object::Dictionary(dictionary! {
            "Type" => "Filespec",
            "UF" => Object::string_literal("huge.bin"),
            "EF" => dictionary! { "UF" => p1_ef_id },
        }),
    );
    doc.objects.insert(
        p1_link_id,
        Object::Dictionary(dictionary! {
            "Subtype" => "Link",
            "Rect" => vec![70.into(), 694.into(), 220.into(), 722.into()],
            "AP" => dictionary! { "N" => p1_ap_id },
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("https://example.com/sparse"),
            },
        }),
    );
    doc.objects.insert(
        p1_file_annot_id,
        Object::Dictionary(dictionary! {
            "Subtype" => "FileAttachment",
            "Rect" => vec![10.into(), 50.into(), 30.into(), 70.into()],
            "FS" => p1_filespec_id,
        }),
    );
    doc.objects.insert(
        p2_content_id,
        Object::Stream(Stream::new(dictionary! {}, page2_content_payload.clone())),
    );
    doc.objects.insert(
        p2_blocked_link_id,
        Object::Dictionary(dictionary! {
            "Subtype" => "Link",
            "Rect" => vec![70.into(), 694.into(), 220.into(), 722.into()],
            "A" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("ftp://example.com/blocked"),
            },
        }),
    );
    // Pad before xref so the 64 KiB startxref tail window does not overlap page 2's objects.
    doc.objects.insert(
        (22, 0),
        Object::Stream(Stream::new(dictionary! {}, vec![b'Z'; 70_000])),
    );

    let pages_id = (2, 0);
    let page1_id = (3, 0);
    let page2_id = (4, 0);
    doc.objects.insert(
        page1_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Im1" => p1_image_id },
            },
            "Contents" => p1_content_id,
            "Annots" => vec![p1_link_id.into(), p1_file_annot_id.into()],
        }),
    );
    doc.objects.insert(
        page2_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p2_content_id,
            "Annots" => vec![p2_blocked_link_id.into()],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
        }),
    );
    doc.objects.insert(
        (1, 0),
        Object::Dictionary(dictionary! { "Type" => "Catalog", "Pages" => pages_id }),
    );
    doc.trailer.set("Root", (1, 0));
    doc.max_id = 22;

    let pdf = save_doc(&mut doc);
    let img_start = find_subslice(&pdf, &image_binary_payload).unwrap() as u64;
    let smask_start = find_subslice(&pdf, &smask_binary_payload).unwrap() as u64;
    let ap_start = find_subslice(&pdf, &ap_binary_payload).unwrap() as u64;
    let ef_start = find_subslice(&pdf, &ef_binary_payload).unwrap() as u64;
    let p2_start = find_subslice(&pdf, &page2_content_payload).unwrap() as u64;

    // 1. Page 1 with includeLinkText=true extracts caption without touching image interior,
    //    image /SMask, /AP, /EF, or page 2 bytes.
    let rec1 = RecordingSource::new(&pdf);
    let res1 = read_annotations(&rec1, pdf.len() as u64, 1, "display", true).unwrap();
    assert_eq!(res1["annotations"][0]["overlaidText"], "Sparse link");
    // Image dictionary skeleton read only touches the initial FIRST_WINDOW_BYTES (4 KiB)
    // header window and never reads the image binary interior.
    let img_interior_start = img_start + (FIRST_WINDOW_BYTES as u64) + 1024;
    let img_interior_end = img_start + (image_binary_payload.len() as u64) - 256;
    assert!(
        !rec1.overlaps(img_interior_start, img_interior_end),
        "must not read Image XObject binary interior"
    );
    assert!(
        !rec1.overlaps(smask_start, smask_start + smask_binary_payload.len() as u64),
        "must not touch Image /SMask object or payload"
    );
    assert!(
        !rec1.overlaps(ap_start, ap_start + ap_binary_payload.len() as u64),
        "must not read /AP /N binary payload"
    );
    assert!(
        !rec1.overlaps(ef_start, ef_start + ef_binary_payload.len() as u64),
        "must not read /EF embedded file binary payload"
    );
    assert!(
        !rec1.overlaps(p2_start, p2_start + page2_content_payload.len() as u64),
        "must not read page 2 /Contents binary payload"
    );
    assert!(
        rec1.total_bytes_read() < 128 * 1024,
        "expected sparse read, got {} bytes",
        rec1.total_bytes_read()
    );

    // 2. Page 2 has only a blocked (non-actionable) link -> even with includeLinkText=true,
    //    page 2 /Contents is never read.
    let rec2 = RecordingSource::new(&pdf);
    let res2 = read_annotations(&rec2, pdf.len() as u64, 2, "display", true).unwrap();
    assert_eq!(res2["annotations"].as_array().unwrap().len(), 1);
    assert!(res2["annotations"][0].get("overlaidText").is_none());
    assert!(
        !rec2.overlaps(p2_start, p2_start + page2_content_payload.len() as u64),
        "must not read page 2 /Contents when no actionable links exist"
    );
}

#[test]
fn blocked_link_labels_are_inert_and_limited_to_legacy_protocols() {
    assert_eq!(
        blocked_link_label("TEL:+15550100").as_deref(),
        Some("tel:+15550100")
    );
    for raw in [
        "file:///document",
        "javascript:alert(1)",
        "data:text/plain,hello",
        "ftp://user:pass@example.org",
        "ftp://",
        "tel:",
        "tel:+123\nxyz",
    ] {
        assert_eq!(blocked_link_label(raw), None, "{raw}");
    }
}

#[test]
fn viewer_session_annotation_budget_is_independent_of_index_warmup() {
    // Many hidden links before the first visible ones put the paginated
    // read near its byte budget. Index reads must not prime that budget.
    let mut annots = Vec::new();
    let mut extras = Vec::new();
    for i in 0..300u32 {
        let id = (4 + i, 0);
        let x = 20 + i % 10 * 55;
        let y = 20 + i / 10 * 25;
        annots.push(Object::Reference(id));
        extras.push((
            id,
            Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "Link",
                "Rect" => vec![x.into(), y.into(), (x + 50).into(), (y + 20).into()],
                "F" => if i < 254 { 2 } else { 4 },
                "A" => dictionary! {
                    "S" => "URI",
                    "URI" => Object::string_literal(format!("https://example.org/a/{i}")),
                },
            }),
        ));
    }
    let pdf = build_single_page_pdf(annots, extras, None);
    let mut session = ViewerSourceSession::persistent(pdf.as_slice(), pdf.len() as u64).unwrap();
    let query = br#"{"kind":"annotations","pageNumber":1,"intent":"display","includeLinkText":true,"startIndex":0}"#;
    let cold = session.read_viewer_data(query).unwrap();
    let warm = session.read_viewer_data(query).unwrap();
    assert_eq!(cold, warm);
    let value: Value = serde_json::from_slice(&warm).unwrap();
    assert_eq!(value["annotations"].as_array().unwrap().len(), 46);
}

#[test]
fn range_cache_coalesces_packed_annotations_while_preserving_budget_enforcement() {
    let mut annots = Vec::new();
    let mut extras = Vec::new();
    for i in 0..30u32 {
        let id = (20 + i, 0);
        annots.push(Object::Reference(id));
        extras.push((
            id,
            Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Link",
                "Rect" => vec![(10 + i * 4).into(), 10.into(), (40 + i * 4).into(), 30.into()],
                "F" => 4,
                "A" => dictionary! {
                    "S" => "URI",
                    "URI" => Object::string_literal(format!("https://example.org/a/{i}")),
                },
            }),
        ));
    }
    let pdf = build_single_page_pdf(annots, extras, None);
    let recording = RecordingSource::new(&pdf);
    let res = read_annotations(&recording, pdf.len() as u64, 1, "display", false).unwrap();
    assert_eq!(res["kind"], "annotations");
    assert_eq!(res["annotations"].as_array().unwrap().len(), 30);
    assert!(
        recording.reads.borrow().len() <= 4,
        "expected <= 4 coalesced host reads, got {}",
        recording.reads.borrow().len()
    );

    // Budget enforcement still triggers when BoundedByteSource wraps RangeCacheSource.
    let cached = RangeCacheSource::new(pdf.as_slice());
    let capped = BoundedByteSource::new(&cached, 64);
    let capped_res = match read_annotations_inner(
        &capped,
        pdf.len() as u64,
        1,
        AnnotationIntent::Display,
        false,
        None,
        MAX_LINK_TEXT_RANGE_BYTES,
    ) {
        Ok(v) => v,
        Err(_) if capped.exceeded.get() => unsupported(),
        Err(e) => panic!("unexpected non-budget error: {e}"),
    };
    assert!(capped.exceeded.get());
    assert_eq!(capped_res, json!({"kind": "unsupported"}));
}

#[test]
fn malformed_choice_options_do_not_hide_neighboring_links() {
    let widget = dictionary! {
        "Subtype" => "Widget", "FT" => "Ch",
        "Rect" => vec![0.into(), 0.into(), 100.into(), 20.into()],
        "Opt" => vec![Object::Array(vec![Object::string_literal("broken")])],
        "V" => Object::string_literal("value"),
    };
    let link = dictionary! {
        "Subtype" => "Link",
        "Rect" => vec![0.into(), 50.into(), 100.into(), 70.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.org/") },
    };
    let bytes = build_single_page_pdf(vec![widget.into(), link.into()], vec![], None);
    let data = read_annotations(bytes.as_slice(), bytes.len() as u64, 1, "display", false).unwrap();
    assert_eq!(data["kind"], "annotations");
    assert_eq!(data["annotations"][0]["fieldValue"], "value");
    assert!(data["annotations"][0]["options"].is_null());
    assert_eq!(data["annotations"][1]["url"], "https://example.org/");
}

#[test]
fn annotation_batches_preserve_complete_records_and_raw_array_indices() {
    // One indirect body keeps the PDF small while the escaped replies span
    // multiple messages. Hidden and null entries still count towards the cursor.
    let text = "ab\n\"".repeat(6400);
    let mut objects = vec![((9, 0), Object::string_literal(text.as_bytes()))];
    let mut entries = vec![Object::Null];
    let mut expected = Vec::new();
    for number in 10..90_u32 {
        let hidden = number % 7 == 0;
        entries.push((number, 0).into());
        objects.push((
            (number, 0),
            Object::Dictionary(dictionary! {
                "Subtype" => "Text", "F" => if hidden { 2 } else { 0 },
                "Contents" => (9, 0), "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            }),
        ));
        if !hidden {
            expected.push(format!("{number}R"));
        }
    }
    let bytes = build_single_page_pdf(entries, objects, None);
    let read = |index: usize| {
        let query =
            json!({"kind": "annotations", "pageNumber": 1, "intent":"display", "startIndex":index});
        let output = read_viewer_data(
            bytes.as_slice(),
            bytes.len() as u64,
            &serde_json::to_vec(&query).unwrap(),
        )
        .unwrap();
        assert!(output.len() <= MAX_OUTPUT_JSON_BYTES);
        serde_json::from_slice::<Value>(&output).unwrap()
    };
    let mut cursor = 0usize;
    let mut ids = Vec::new();
    loop {
        let batch = read(cursor);
        for note in batch["annotations"].as_array().unwrap() {
            assert_eq!(note["contentsObj"]["str"], text);
            ids.push(note["id"].as_str().unwrap().to_string());
        }
        let Some(next) = batch["nextIndex"].as_u64() else {
            break;
        };
        assert!(next as usize > cursor && next < 81);
        cursor = next as usize;
    }
    assert!(cursor > 0);
    assert_eq!(ids, expected);
    assert_eq!(read(82), unsupported());
}
