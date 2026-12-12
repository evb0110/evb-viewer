use super::*;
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

fn read_fixture_annotations(rel: &str, page_number: u32, intent: &str) -> Value {
    let path = fixture_path(rel);
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("failed to read {path:?}: {err}"));
    read_annotations(bytes.as_slice(), bytes.len() as u64, page_number, intent)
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
    let err = read_annotations(bytes.as_slice(), bytes.len() as u64, 1, "display")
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
    let result = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display").unwrap();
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
    let display = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "display").unwrap();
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
    let print = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "print").unwrap();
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
    let any = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "any").unwrap();
    let any_list = any["annotations"].as_array().unwrap();
    assert_eq!(any_list.len(), 7);
    assert_eq!(any_list[0]["id"], "10R");
    assert_eq!(any_list[0]["hidden"], true);

    // Unknown intent returns unsupported.
    let unknown = read_annotations(pdf.as_slice(), pdf.len() as u64, 1, "invalid").unwrap();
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
    let result = read_annotations(&recording, pdf.len() as u64, 1, "display").unwrap();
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
            "display"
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
        read_annotations(bad_rect.as_slice(), bad_rect.len() as u64, 1, "display").unwrap(),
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
            "display"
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
    let inline_res =
        read_annotations(inline_pdf.as_slice(), inline_pdf.len() as u64, 1, "display").unwrap();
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
    let dup_res = read_annotations(dup_pdf.as_slice(), dup_pdf.len() as u64, 1, "display").unwrap();
    assert_eq!(dup_res["annotations"].as_array().unwrap().len(), 1);
    assert_eq!(dup_res["annotations"][0]["id"], "10R");

    // 6. Direct range-budget check using BoundedByteSource with a small cap
    let capped = BoundedByteSource::new(dup_pdf.as_slice(), 32);
    let capped_res =
        match read_annotations_inner(&capped, dup_pdf.len() as u64, 1, AnnotationIntent::Display) {
            Ok(v) => v,
            Err(_) if capped.exceeded.get() => unsupported(),
            Err(e) => panic!("unexpected non-budget error: {e}"),
        };
    assert!(capped.exceeded.get());
    assert_eq!(capped_res, json!({"kind": "unsupported"}));
}
