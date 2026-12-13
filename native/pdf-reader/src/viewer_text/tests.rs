use super::{
    cmap, extract_link_captions, extract_page_content, fonts, read_page_text,
    read_page_text_with_limits, text_run, Decline, Limits, LinkTextTarget, TextBox, TextOptions,
    MAX_DIFFERENCES_LEN,
};
use crate::pdf_source::SourcePdf;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use serde_json::Value;

fn build_annot_test_pdf(annots: Option<Object>, catalog_lang: Option<&str>) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Body) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        "Contents" => content_id,
    };
    if let Some(a) = annots {
        page.set("Annots", a);
    }
    doc.objects.insert(page_id, Object::Dictionary(page));
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    if let Some(lang) = catalog_lang {
        catalog.set("Lang", Object::string_literal(lang));
    }
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page_id)
}

fn add_helv_winansi(doc: &mut Document) -> ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    })
}

fn add_type0_identity_h(
    doc: &mut Document,
    base_font: &str,
    dw: i64,
    w: Vec<Object>,
    cmap_bytes: &[u8],
) -> ObjectId {
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => base_font,
        "DW" => dw,
        "W" => w,
    });
    let mut cmap_stream = Stream::new(dictionary! {}, cmap_bytes.to_vec());
    let _ = cmap_stream.compress();
    let cmap_id = doc.add_object(cmap_stream);
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => base_font,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => cmap_id,
    })
}

fn single_page_helv_pdf(stream_bytes: &[u8]) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let mut stream = Stream::new(dictionary! {}, stream_bytes.to_vec());
    let _ = stream.compress();
    let cid = doc.add_object(stream);
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page_id)
}

fn open_and_read(bytes: &[u8], page_id: ObjectId, options: &TextOptions) -> Vec<u8> {
    let pdf = SourcePdf::open_plaintext(bytes, bytes.len() as u64).unwrap();
    read_page_text(&pdf, page_id, options).unwrap()
}

fn open_and_read_json(bytes: &[u8], page_id: ObjectId, options: &TextOptions) -> Value {
    let raw = open_and_read(bytes, page_id, options);
    serde_json::from_slice(&raw).unwrap()
}

fn joined_text(json: &Value) -> String {
    json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| {
            let s = entry.get("str")?.as_str()?;
            let eol = entry
                .get("hasEOL")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(if eol { format!("{s}\n") } else { s.to_string() })
        })
        .collect()
}

const IDENTITY_CMAP: &[u8] = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
1 beginbfrange <0000> <FFFF> <0000> endbfrange
endcmap
end
end";

// ---------------------------------------------------------------------------
// 1. Options Serde & API Contract
// ---------------------------------------------------------------------------

#[test]
fn text_options_deserializes_camel_case_defaults_and_rejects_unknown_fields() {
    let defaults: TextOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(
        defaults,
        TextOptions {
            include_marked_content: false,
            disable_normalization: false,
            text_box: TextBox::View,
            apply_actual_text: false,
            include_annotation_text: false,
            omit_unmapped_text: false,
            include_char_metrics: false,
        }
    );

    let full: TextOptions = serde_json::from_str(
        r#"{
            "includeMarkedContent": true,
            "disableNormalization": true,
            "textBox": "media",
            "applyActualText": true,
            "includeAnnotationText": true,
            "omitUnmappedText": true,
            "includeCharMetrics": true
        }"#,
    )
    .unwrap();
    assert!(full.include_marked_content);
    assert!(full.disable_normalization);
    assert_eq!(full.text_box, TextBox::Media);
    assert!(full.apply_actual_text);
    assert!(full.include_annotation_text);
    assert!(full.omit_unmapped_text);
    assert!(full.include_char_metrics);

    let bad = serde_json::from_str::<TextOptions>(r#"{"unknownFlag": true}"#);
    assert!(bad.is_err());
    let bad_box = serde_json::from_str::<TextOptions>(r#"{"textBox": "crop"}"#);
    assert!(bad_box.is_err());
}

// ---------------------------------------------------------------------------
// 2. Range-Backed SourcePdf Skeleton Streams (`load_viewer_page_source`)
// ---------------------------------------------------------------------------

#[test]
fn reads_range_backed_viewer_page_source_with_unread_contents_form_and_tounicode() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_type0_identity_h(&mut doc, "RangeCID", 600, vec![], IDENTITY_CMAP);
    let mut form_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 50.into()],
        },
        b"BT /F1 12 Tf 72 680 Td <0046006F0072006D> Tj ET".to_vec(),
    );
    let _ = form_stream.compress();
    let form_id = doc.add_object(form_stream);
    let mut content_stream = Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td <0050006100670065> Tj ET /Fm0 Do".to_vec(),
    );
    let _ = content_stream.compress();
    let content_id = doc.add_object(content_stream);
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => f1 },
                "XObject" => dictionary! { "Fm0" => form_id },
            },
            "Contents" => content_id,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // `load_viewer_page_source` keeps /Contents, Form, and /ToUnicode streams
    // as unread skeletons in `pdf.document` and fetches bytes on demand via `with_bytes`.
    let (pdf, resolved_page_id) =
        crate::pdf_source::load_viewer_page_source(bytes.as_slice(), bytes.len() as u64, 1)
            .unwrap();
    assert_eq!(resolved_page_id, page_id);
    assert!(pdf
        .document
        .get_object(content_id)
        .unwrap()
        .as_stream()
        .unwrap()
        .content
        .is_empty());

    let raw = read_page_text(&pdf, resolved_page_id, &TextOptions::default()).unwrap();
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "PageForm");
}

// ---------------------------------------------------------------------------
// 3. `includeAnnotationText`: Visible `/AP /N`, Widget `/AS`, & Fail-Closed Rules
// ---------------------------------------------------------------------------

#[test]
fn include_annotation_text_allows_no_appearance_and_fails_closed_on_malformed_or_unread_annots() {
    let annot = Object::Dictionary(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![72.into(), 600.into(), 200.into(), 650.into()],
        "Contents" => Object::string_literal("Note"),
    });
    let (bytes_with_annot, page_with_annot) =
        build_annot_test_pdf(Some(Object::Array(vec![annot])), Some("en-US"));

    // Annotation with no /AP is allowed when includeAnnotationText=true
    let opts_with_annot = TextOptions {
        include_annotation_text: true,
        ..TextOptions::default()
    };
    let ok_no_ap = open_and_read(&bytes_with_annot, page_with_annot, &opts_with_annot);
    let json_no_ap: Value = serde_json::from_slice(&ok_no_ap).unwrap();
    assert_eq!(joined_text(&json_no_ap), "Body");
    assert_eq!(json_no_ap["lang"], "en-US");

    // includeAnnotationText=false -> succeeds even though page has /Annots
    let ok = open_and_read(&bytes_with_annot, page_with_annot, &TextOptions::default());
    let json: Value = serde_json::from_slice(&ok).unwrap();
    assert_eq!(joined_text(&json), "Body");
    assert_eq!(json["lang"], "en-US");

    // Page with empty /Annots [] -> includeAnnotationText=true succeeds
    let (bytes_empty_annot, page_empty_annot) =
        build_annot_test_pdf(Some(Object::Array(vec![])), None);
    let ok_empty = open_and_read(&bytes_empty_annot, page_empty_annot, &opts_with_annot);
    let json_empty: Value = serde_json::from_slice(&ok_empty).unwrap();
    assert_eq!(joined_text(&json_empty), "Body");

    // Page with non-array /Annots -> fails closed with b"null"
    let (bytes_bad_annot, page_bad_annot) = build_annot_test_pdf(Some(Object::Integer(42)), None);
    assert_eq!(
        open_and_read(&bytes_bad_annot, page_bad_annot, &opts_with_annot),
        b"null"
    );

    // Sparse-loaded page with indirect /Annots left unread -> fails closed with b"null"
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Body) Tj ET".to_vec(),
    ));
    let annot_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![72.into(), 600.into(), 200.into(), 650.into()],
    });
    let annots_array_id = doc.add_object(Object::Array(vec![annot_id.into()]));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => content_id,
            "Annots" => annots_array_id,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut sparse_bytes = Vec::new();
    doc.save_to(&mut sparse_bytes).unwrap();
    let (sparse_pdf, sparse_page_id) = crate::pdf_source::load_viewer_page_source(
        sparse_bytes.as_slice(),
        sparse_bytes.len() as u64,
        1,
    )
    .unwrap();
    assert_eq!(
        read_page_text(&sparse_pdf, sparse_page_id, &opts_with_annot).unwrap(),
        b"null"
    );
}

#[test]
fn annotation_text_hidden_noview_skip_visible_flags_and_boundary_eol_semantics() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let bad_vertical_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "VertBad",
        "Encoding" => "Identity-V",
    });

    // Hidden (bit 2 = 2) and NoView (bit 6 = 32) / Print|NoView (36) are skipped
    // even when their /AP /N references an unsupported vertical font.
    let bad_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FV" => bad_vertical_font } },
        },
        b"BT /FV 12 Tf 0 4 Td <0041> Tj ET".to_vec(),
    ));
    let vector_only_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
        },
        b"0 0 100 20 re S".to_vec(),
    ));
    let visible_ap_1 = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 120.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"/Tx BMC BT /F1 12 Tf 4 6 Td (FirstNote) Tj ET EMC".to_vec(),
    ));
    let visible_ap_2 = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 120.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 10 Tf 4 6 Td (SecondNote) Tj ET".to_vec(),
    ));

    let annots = vec![
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 2,
            "Rect" => vec![72.into(), 640.into(), 192.into(), 660.into()],
            "AP" => dictionary! { "N" => bad_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 36,
            "Rect" => vec![72.into(), 610.into(), 192.into(), 630.into()],
            "AP" => dictionary! { "N" => bad_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Square", "F" => 4,
            "Rect" => vec![72.into(), 580.into(), 172.into(), 600.into()],
            "AP" => dictionary! { "N" => vector_only_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 20, // Print | NoRotate
            "Rect" => vec![72.into(), 540.into(), 192.into(), 560.into()],
            "AP" => dictionary! { "N" => visible_ap_1 },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "F" => 1, // Invisible (still included by PDF.js)
            "Rect" => vec![72.into(), 500.into(), 192.into(), 520.into()],
            "AP" => dictionary! { "N" => visible_ap_2 },
        }),
    ];
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Body) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => content_id,
            "Annots" => annots,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // With marked content enabled, boundary EOL is inserted right before the
    // annotation's first text item (after leading /Tx beginMarkedContent).
    let opts = TextOptions {
        include_marked_content: true,
        include_annotation_text: true,
        ..TextOptions::default()
    };
    let raw = open_and_read(&bytes, page_id, &opts);
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "Body\nFirstNote\nSecondNote");
    let items = json["items"].as_array().unwrap();
    assert_eq!(items[0]["str"], "Body");
    assert_eq!(items[1]["type"], "beginMarkedContent");
    assert_eq!(items[1]["tag"], "Tx");
    assert_eq!(items[2]["str"], "");
    assert_eq!(items[2]["hasEOL"], true);
    assert_eq!(items[2]["transform"], items[3]["transform"]);
    assert_eq!(items[2]["fontName"], items[3]["fontName"]);
    assert_eq!(items[3]["str"], "FirstNote");

    // Empty page (no /Contents) with annotation emits no leading empty EOL item.
    let mut empty_doc = Document::with_version("1.7");
    let ef1 = add_helv_winansi(&mut empty_doc);
    let e_ap = empty_doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => ef1 } },
        },
        b"BT /F1 12 Tf 4 4 Td (OnlyAnnot) Tj ET".to_vec(),
    ));
    let epages = empty_doc.new_object_id();
    let epage = empty_doc.new_object_id();
    empty_doc.objects.insert(
        epages,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![epage.into()], "Count" => 1 },
        ),
    );
    empty_doc.objects.insert(
        epage,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => epages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "FreeText",
                "Rect" => vec![50.into(), 500.into(), 150.into(), 520.into()],
                "AP" => dictionary! { "N" => e_ap },
            })],
        }),
    );
    let ecat = empty_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => epages });
    empty_doc.trailer.set("Root", ecat);
    let mut ebytes = Vec::new();
    empty_doc.save_to(&mut ebytes).unwrap();
    let eraw = open_and_read(
        &ebytes,
        epage,
        &TextOptions {
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let ejson: Value = serde_json::from_slice(&eraw).unwrap();
    assert_eq!(ejson["items"].as_array().unwrap().len(), 1);
    assert_eq!(joined_text(&ejson), "OnlyAnnot");
}

#[test]
fn annotation_text_widget_as_state_resolution_and_missing_states() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let bad_vertical_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "VertUnused",
        "Encoding" => "Identity-V",
    });

    let yes_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 80.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 12 Tf 4 4 Td (Checked) Tj ET".to_vec(),
    ));
    let off_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 80.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 12 Tf 4 4 Td (Unchecked) Tj ET".to_vec(),
    ));
    let bad_unselected_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 80.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FV" => bad_vertical_font } },
        },
        b"BT /FV 12 Tf <0041> Tj ET".to_vec(),
    ));

    let annots = vec![
        // Active /AS /Yes resolves Yes stream and ignores unsupported /Off state
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "F" => 4,
            "Rect" => vec![72.into(), 600.into(), 152.into(), 620.into()],
            "AS" => "Yes",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => yes_ap, "Off" => bad_unselected_ap } },
        }),
        // Active /AS /Off resolves Off stream
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "F" => 4,
            "Rect" => vec![72.into(), 560.into(), 152.into(), 580.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => yes_ap, "Off" => off_ap } },
        }),
        // Missing /AS on state subdictionary -> skipped cleanly
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "F" => 4,
            "Rect" => vec![72.into(), 520.into(), 152.into(), 540.into()],
            "AP" => dictionary! { "N" => dictionary! { "Yes" => bad_unselected_ap } },
        }),
        // /AS names absent state -> skipped cleanly
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "F" => 4,
            "Rect" => vec![72.into(), 480.into(), 152.into(), 500.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => bad_unselected_ap } },
        }),
    ];
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => annots,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "Checked\nUnchecked");
}

#[test]
fn annotation_text_bbox_matrix_rect_and_rotation_mapping() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);

    // 1. Non-zero BBox [-10, -5, 90, 25] (100x30) scaled 2x into unnormalized Rect [300, 560, 100, 500] (200x60)
    //    Point (0, 0) in AP space -> (100 - (-10)*2, 500 - (-5)*2) = (120, 510), font size 10 -> 20
    let scaled_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![(-10).into(), (-5).into(), 90.into(), 25.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 10 Tf 0 0 Td (Scaled) Tj ET".to_vec(),
    ));

    // 2. 90-degree CCW rotated /Matrix [0, 1, -1, 0, 20, 0] with BBox [0, 0, 60, 20]
    //    Transformed BBox AABB is [0, 0, 20, 60], mapped into Rect [400, 300, 420, 360]
    //    appearanceMatrix = [0, 1, -1, 0, 420, 300]; text at (5, 4) -> (416, 305)
    let rot90_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 60.into(), 20.into()],
            "Matrix" => vec![0.into(), 1.into(), (-1).into(), 0.into(), 20.into(), 0.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 10 Tf 5 4 Td (RotA) Tj 0 -12 Td (RotB) Tj ET".to_vec(),
    ));

    // 3. Degenerate BBox [0, 0, 0, 20] falls back to translate [1, 0, 0, 1, rect[0], rect[1]]
    let degen_bbox_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 0.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 10 Tf 2 3 Td (DegenBBox) Tj ET".to_vec(),
    ));

    // 4. Degenerate Rect [50, 50, 50, 80] is skipped
    let annots = vec![
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText",
            "Rect" => vec![300.into(), 560.into(), 100.into(), 500.into()],
            "AP" => dictionary! { "N" => scaled_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText",
            "Rect" => vec![400.into(), 300.into(), 420.into(), 360.into()],
            "AP" => dictionary! { "N" => rot90_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText",
            "Rect" => vec![80.into(), 200.into(), 180.into(), 220.into()],
            "AP" => dictionary! { "N" => degen_bbox_ap },
        }),
        Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText",
            "Rect" => vec![50.into(), 50.into(), 50.into(), 80.into()],
            "AP" => dictionary! { "N" => scaled_ap },
        }),
    ];

    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Rotate" => 90,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => annots,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "Scaled\nRotA\nRotB\nDegenBBox");

    let text_items: Vec<&Value> = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["str"].as_str().unwrap_or("").is_empty())
        .collect();
    // Scaled item: [20, 0, 0, 20, 120, 510]
    let t0 = text_items[0]["transform"].as_array().unwrap();
    assert!((t0[0].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((t0[3].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((t0[4].as_f64().unwrap() - 120.0).abs() < 1e-6);
    assert!((t0[5].as_f64().unwrap() - 510.0).abs() < 1e-6);
    // Rotated 90 deg CCW item: [0, 10, -10, 0, 416, 305]
    let t1 = text_items[1]["transform"].as_array().unwrap();
    assert!((t1[0].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((t1[1].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert!((t1[2].as_f64().unwrap() - (-10.0)).abs() < 1e-6);
    assert!((t1[3].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((t1[4].as_f64().unwrap() - 416.0).abs() < 1e-6);
    assert!((t1[5].as_f64().unwrap() - 305.0).abs() < 1e-6);
    // Degenerate BBox item: [10, 0, 0, 10, 82, 203]
    let t3 = text_items[3]["transform"].as_array().unwrap();
    assert!((t3[4].as_f64().unwrap() - 82.0).abs() < 1e-6);
    assert!((t3[5].as_f64().unwrap() - 203.0).abs() < 1e-6);
}

#[test]
fn annotation_text_local_inherited_fonts_and_form_resource_scopes() {
    let mut doc = Document::with_version("1.7");
    let helv = add_helv_winansi(&mut doc);
    let courier = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
        "Encoding" => "WinAnsiEncoding",
    });
    let times = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Times-Roman",
        "Encoding" => "WinAnsiEncoding",
    });

    // Nested Form with its own /Resources shadowing /F1 -> Times-Roman
    let form_own_res = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => times } },
        },
        b"BT /F1 12 Tf 0 4 Td (FormOwn) Tj ET".to_vec(),
    ));
    // Nested Form without /Resources inherits enclosing annotation's /F1 -> Courier
    let form_inherit_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
        },
        b"BT /F1 12 Tf 0 4 Td (FormInh) Tj ET".to_vec(),
    ));

    // Annot 1: local /Resources shadows /F1 -> Courier and invokes both nested Forms
    let ap_local = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 40.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => courier },
                "XObject" => dictionary! { "FOwn" => form_own_res, "FInh" => form_inherit_ap },
            },
        },
        b"BT /F1 12 Tf 4 24 Td (Local) Tj ET /FOwn Do /FInh Do".to_vec(),
    ));
    // Annot 2: no /Resources -> inherits page /Resources (/F1 -> Helvetica)
    let ap_inherit_page = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 150.into(), 20.into()],
        },
        b"BT /F1 12 Tf 4 4 Td (InheritPage) Tj ET".to_vec(),
    ));

    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Page) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => helv } },
            "Contents" => content_id,
            "Annots" => vec![
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 600.into(), 272.into(), 640.into()],
                    "AP" => dictionary! { "N" => ap_local },
                }),
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 540.into(), 222.into(), 560.into()],
                    "AP" => dictionary! { "N" => ap_inherit_page },
                }),
            ],
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "Page\nLocalFormOwnFormInh\nInheritPage");

    let text_items: Vec<&Value> = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["str"].as_str().unwrap_or("").is_empty())
        .collect();
    let styles = &json["styles"];
    let fam = |idx: usize| {
        styles[text_items[idx]["fontName"].as_str().unwrap()]["fontFamily"]
            .as_str()
            .unwrap()
    };
    assert_eq!(fam(0), "sans-serif"); // Page (Helvetica)
    assert_eq!(fam(1), "monospace"); // Local (Courier)
    assert_eq!(fam(2), "serif"); // FormOwn (Times-Roman)
    assert_eq!(fam(3), "monospace"); // FormInh (inherited Courier from AP)
    assert_eq!(fam(4), "sans-serif"); // InheritPage (inherited Helvetica from Page)
    assert_eq!(text_items[0]["fontName"], text_items[4]["fontName"]);
}

#[test]
fn annotation_text_media_box_clipping_and_actual_text_in_appearances() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let prop_named = doc.add_object(dictionary! {
        "ActualText" => Object::string_literal("NamedReplacement"),
    });
    // Annotation placed at y=600..640: OUTSIDE CropBox [0,0,612,400], INSIDE MediaBox [0,0,612,792]
    let outside_crop_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 40.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => f1 },
                "Properties" => dictionary! { "P1" => prop_named },
            },
        },
        b"BT /F1 12 Tf 4 20 Td /Span /P1 BDC (x) Tj EMC 0 -16 Td /Span << /ActualText (InlineRep) >> BDC (y) Tj EMC ET".to_vec(),
    ));
    let inside_crop_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 30.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 12 Tf 4 8 Td (InCrop) Tj ET".to_vec(),
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 200 Td (Body) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "CropBox" => vec![0.into(), 0.into(), 612.into(), 400.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => content_id,
            "Annots" => vec![
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 600.into(), 272.into(), 640.into()],
                    "AP" => dictionary! { "N" => outside_crop_ap },
                }),
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 100.into(), 272.into(), 130.into()],
                    "AP" => dictionary! { "N" => inside_crop_ap },
                }),
            ],
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // textBox: View clips out annotation outside CropBox
    let view_raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            text_box: TextBox::View,
            apply_actual_text: true,
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let view_json: Value = serde_json::from_slice(&view_raw).unwrap();
    assert_eq!(joined_text(&view_json), "Body\nInCrop");

    // textBox: Media + applyActualText (catalog & ocr-probe options) includes both!
    let media_raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            text_box: TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            disable_normalization: true,
            ..TextOptions::default()
        },
    );
    let media_json: Value = serde_json::from_slice(&media_raw).unwrap();
    assert_eq!(
        joined_text(&media_json),
        "Body\nNamedReplacement\nInlineRep\nInCrop"
    );
    let named_item = media_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["str"] == "NamedReplacement")
        .unwrap();
    assert_eq!(named_item["actualText"], true);

    // Orphan /ActualText inside annotation appearance sets hasUnsupportedActualText: true
    let mut orphan_doc = Document::with_version("1.7");
    let of1 = add_helv_winansi(&mut orphan_doc);
    let orphan_ap = orphan_doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => of1 } },
        },
        b"/Span << /ActualText (OrphanInAnnot) >> BDC EMC".to_vec(),
    ));
    let opages = orphan_doc.new_object_id();
    let opage = orphan_doc.new_object_id();
    orphan_doc.objects.insert(
        opages,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![opage.into()], "Count" => 1 },
        ),
    );
    orphan_doc.objects.insert(
        opage,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => opages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "FreeText",
                "Rect" => vec![72.into(), 500.into(), 172.into(), 520.into()],
                "AP" => dictionary! { "N" => orphan_ap },
            })],
        }),
    );
    let ocat = orphan_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => opages });
    orphan_doc.trailer.set("Root", ocat);
    let mut obytes = Vec::new();
    orphan_doc.save_to(&mut obytes).unwrap();
    let oraw = open_and_read(
        &obytes,
        opage,
        &TextOptions {
            text_box: TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            ..TextOptions::default()
        },
    );
    let ojson: Value = serde_json::from_slice(&oraw).unwrap();
    assert_eq!(ojson["hasUnsupportedActualText"], true);
}

#[test]
fn annotation_text_unsupported_is_all_or_nothing_and_enforces_work_limits() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let bad_vertical = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "VertFail",
        "Encoding" => "Identity-V",
    });
    let good_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 12 Tf 4 4 Td (GoodAnnot) Tj ET".to_vec(),
    ));
    let bad_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FV" => bad_vertical } },
        },
        b"BT /FV 12 Tf 4 4 Td <0041> Tj ET".to_vec(),
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (GoodBody) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => content_id,
            "Annots" => vec![
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 600.into(), 172.into(), 620.into()],
                    "AP" => dictionary! { "N" => good_ap },
                }),
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 560.into(), 172.into(), 580.into()],
                    "AP" => dictionary! { "N" => bad_ap },
                }),
            ],
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bad_bytes = Vec::new();
    doc.save_to(&mut bad_bytes).unwrap();

    // Second annotation's unsupported font causes whole-page b"null" (all-or-nothing)
    let opts = TextOptions {
        include_annotation_text: true,
        ..TextOptions::default()
    };
    assert_eq!(open_and_read(&bad_bytes, page_id, &opts), b"null");

    // Circular Form inside annotation referencing the appearance stream itself -> b"null"
    let mut cyc_doc = Document::with_version("1.7");
    let cyc_ap_id = cyc_doc.new_object_id();
    cyc_doc.objects.insert(
        cyc_ap_id,
        Object::Stream(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Self" => cyc_ap_id } },
            },
            b"/Self Do".to_vec(),
        )),
    );
    let cpages = cyc_doc.new_object_id();
    let cpage = cyc_doc.new_object_id();
    cyc_doc.objects.insert(
        cpages,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![cpage.into()], "Count" => 1 },
        ),
    );
    cyc_doc.objects.insert(
        cpage,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => cpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "FreeText",
                "Rect" => vec![72.into(), 600.into(), 172.into(), 620.into()],
                "AP" => dictionary! { "N" => cyc_ap_id },
            })],
        }),
    );
    let ccat = cyc_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => cpages });
    cyc_doc.trailer.set("Root", ccat);
    let mut cyc_bytes = Vec::new();
    cyc_doc.save_to(&mut cyc_bytes).unwrap();
    assert_eq!(open_and_read(&cyc_bytes, cpage, &opts), b"null");

    // Work limits enforced across page + annotations: max_annotations,
    // max_annotation_appearances, max_total_content_bytes, max_operations, max_glyphs
    let mut lim_doc = Document::with_version("1.7");
    let lf1 = add_helv_winansi(&mut lim_doc);
    let lap = lim_doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => lf1 } },
        },
        b"BT /F1 12 Tf 4 4 Td (NoteText) Tj ET".to_vec(),
    ));
    let lcid = lim_doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (Body) Tj ET".to_vec(),
    ));
    let lpages = lim_doc.new_object_id();
    let lpage = lim_doc.new_object_id();
    lim_doc.objects.insert(
        lpages,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![lpage.into()], "Count" => 1 },
        ),
    );
    lim_doc.objects.insert(
        lpage,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => lpages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => lf1 } },
            "Contents" => lcid,
            "Annots" => vec![
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 600.into(), 172.into(), 620.into()],
                    "AP" => dictionary! { "N" => lap },
                }),
                Object::Dictionary(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText",
                    "Rect" => vec![72.into(), 560.into(), 172.into(), 580.into()],
                    "AP" => dictionary! { "N" => lap },
                }),
            ],
        }),
    );
    let lcat = lim_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => lpages });
    lim_doc.trailer.set("Root", lcat);
    let mut lbytes = Vec::new();
    lim_doc.save_to(&mut lbytes).unwrap();
    let lpdf = SourcePdf::open_plaintext(lbytes.as_slice(), lbytes.len() as u64).unwrap();

    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_annotations: 1,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_annotation_appearances: 1,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_total_content_bytes: 50,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_operations: 8,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_glyphs: 10,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
    assert_eq!(
        read_page_text_with_limits(
            &lpdf,
            lpage,
            &opts,
            Limits {
                max_output_items: 2,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
}

// ---------------------------------------------------------------------------
// 4. Encodings, AGL Differences (incl. Cyrillic/Hebrew), & ToUnicode CMap
// ---------------------------------------------------------------------------

#[test]
fn simple_encoding_fallback_does_not_replace_explicitly_invalid_mappings() {
    for mapping in [
        "1 beginbfchar <42> <> endbfchar",
        "1 beginbfchar <42> <D800> endbfchar",
        "1 beginbfrange <41> <42> <FFFF> endbfrange",
    ] {
        let mut doc = Document::with_version("1.7");
        let cmap = doc.add_object(Stream::new(
            dictionary! {},
            format!(
                "begincmap 1 begincodespacerange <00> <FF> endcodespacerange {mapping} endcmap"
            )
            .into_bytes(),
        ));
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding", "ToUnicode" => cmap,
        });
        let (bytes, page) =
            build_single_page_with_font(font, b"BT /F1 12 Tf 72 720 Td (BC) Tj ET", &mut doc);
        let source = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&source, page, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnmappedCharacterCode),
            "{mapping}"
        );
    }
}

#[test]
fn simple_encodings_differences_and_partial_tounicode_fallback() {
    let mut doc = Document::with_version("1.7");
    let enc_id = doc.add_object(dictionary! {
        "Type" => "Encoding",
        "BaseEncoding" => "StandardEncoding",
        "Differences" => vec![
            Object::Integer(1),
            Object::Name(b"fi".to_vec()),
            Object::Name(b"f_f_i".to_vec()),
            Object::Name(b"uni03B1".to_vec()),
            Object::Name(b"afii10017".to_vec()), // Cyrillic А via lopdf AGL
            Object::Name(b"afii57664".to_vec()), // Hebrew א via lopdf AGL
            Object::Name(b"Euro.oldstyle".to_vec()),
        ],
    });
    let widths = vec![Object::Integer(500); 127];
    let cmap = doc.add_object(Stream::new(
        dictionary! {},
        b"begincmap 1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <07> <0066006C> endbfchar endcmap".to_vec(),
    ));
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Custom",
        "Encoding" => enc_id,
        "FirstChar" => 0,
        "LastChar" => 126,
        "Widths" => widths,
        "ToUnicode" => cmap,
    });
    let cid = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td <010203040607> Tj ( ok) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // Normalized: fi ligature (\u{FB01}) expands to "fi"
    let raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "fiffi\u{03B1}\u{0410}\u{20AC}fl ok");

    // Raw (disableNormalization=true): keeps the named ligatures intact
    let raw_unnorm = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            disable_normalization: true,
            ..TextOptions::default()
        },
    );
    let json_unnorm: Value = serde_json::from_slice(&raw_unnorm).unwrap();
    assert_eq!(
        joined_text(&json_unnorm),
        "\u{FB01}\u{FB03}\u{03B1}\u{0410}\u{20AC}fl ok"
    );
}

#[test]
fn type0_tounicode_overlapping_ranges_cyrillic_ligatures_and_astral_surrogates() {
    let cmap = b"begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
2 beginbfchar
<0001> <006600660069>
<0002> <D83DDE00>
endbfchar
3 beginbfrange
<0010> <0020> <0041>
<0015> <0018> <0030>
<0030> <0030> [<041F04400438043204350442>]
endbfrange
1 beginbfchar
<0016> <005A>
endbfchar
endcmap";
    let mut doc = Document::with_version("1.7");
    let f1 = add_type0_identity_h(&mut doc, "TestCID", 600, vec![], cmap);
    // 0010 -> 'A', 0014 -> 'E', 0015 -> '0', 0016 -> 'Z' (bfchar overrides range), 0017 -> '2', 0019 -> 'J' (right remnant!)
    let cid = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td <00010002> Tj 0 -20 Td <001000140015001600170019> Tj 0 -20 Td <0030> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        joined_text(&json),
        "ffi\u{1F600}\nAE0Z2J\n\u{041F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"
    );
}

// ---------------------------------------------------------------------------
// 5. ActualText, Marked Content, Invisible OCR, Mirrored RTL, Hebrew & Arabic
// ---------------------------------------------------------------------------

#[test]
fn actual_text_marked_content_and_unsupported_actual_text() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let p_le = doc.add_object(dictionary! {
        "ActualText" => Object::String(vec![0xFF, 0xFE, b'H', 0x00, b'i', 0x00], StringFormat::Hexadecimal),
    });
    let p_u8 = doc.add_object(dictionary! {
        "ActualText" => Object::String(b"\xEF\xBB\xBF\x1Ben-US\x1BUTF8".to_vec(), StringFormat::Literal),
    });
    let p_mcid = doc.add_object(dictionary! {
        "MCID" => 7,
        "ActualText" => Object::String(b"\xFE\xFF\x00O\x00K".to_vec(), StringFormat::Hexadecimal),
    });
    let cid = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td /Span /LE BDC (x) Tj EMC 0 -20 Td /Span /U8 BDC (y) Tj EMC 0 -20 Td /P /MC BDC (z) Tj EMC /Span << /ActualText (Orphan) >> BDC EMC ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => f1 },
                "Properties" => dictionary! { "LE" => p_le, "U8" => p_u8, "MC" => p_mcid },
            },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let opts = TextOptions {
        include_marked_content: true,
        apply_actual_text: true,
        ..TextOptions::default()
    };
    let raw = open_and_read(&bytes, page_id, &opts);
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(json["hasUnsupportedActualText"], true);
    assert_eq!(joined_text(&json), "Hi\nUTF8\nOK");

    let items = json["items"].as_array().unwrap();
    let mcid_marker = items
        .iter()
        .find(|e| e.get("id").and_then(Value::as_str).is_some())
        .expect("expected MCID marked content marker");
    assert_eq!(mcid_marker["type"], "beginMarkedContentProps");
    assert_eq!(mcid_marker["tag"], "P");
    assert_eq!(mcid_marker["id"], format!("p{}R_mc7", page_id.0));
}

#[test]
fn invisible_ocr_mirrored_rtl_hebrew_and_arabic_bidi() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_type0_identity_h(&mut doc, "UniOCR", 600, vec![], IDENTITY_CMAP);
    // Line 1: 3 Tr mirrored-RTL Hebrew with niqqud (הַ + קְ)
    // Line 2: Visual Hebrew (םולש -> שלום)
    // Line 3: Visual Arabic (ابحرم -> مرحبا)
    // Line 4: Logical ActualText Hebrew (שלום -> kept logical, dir="rtl")
    let content = b"\
BT
3 Tr
/F1 12.001 Tf -1 0 0 1 200 720 Tm <05D405B7> Tj
/F1 12.002 Tf -1 0 0 1 192 720 Tm <05E705B0> Tj
0 Tr
/F1 14 Tf 1 0 0 1 72 680 Tm <05DD05D505DC05E9> Tj
0 -24 Td <06270628062D06310645> Tj
0 -24 Td /Span << /ActualText <FEFF05E905DC05D505DD> >> BDC <05DD05D505DC05E9> Tj EMC
ET";
    let cid = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let opts = TextOptions {
        apply_actual_text: true,
        ..TextOptions::default()
    };
    let raw = open_and_read(&bytes, page_id, &opts);
    let json: Value = serde_json::from_slice(&raw).unwrap();
    let text_items: Vec<&Value> = json["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| {
            i.get("str")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
        .collect();
    assert_eq!(text_items.len(), 5);
    // Mirrored RTL chunks preserve negative transform[0] and RTL dir
    assert!(text_items[0]["transform"][0].as_f64().unwrap() < 0.0);
    assert_eq!(text_items[0]["dir"], "rtl");
    assert_eq!(text_items[1]["dir"], "rtl");
    // Visual Hebrew & Arabic reordered to logical
    assert_eq!(text_items[2]["str"], "\u{05E9}\u{05DC}\u{05D5}\u{05DD}");
    assert_eq!(text_items[2]["dir"], "rtl");
    assert_eq!(
        text_items[3]["str"],
        "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}"
    );
    assert_eq!(text_items[3]["dir"], "rtl");
    // ActualText Hebrew kept logical with actualText=true
    assert_eq!(text_items[4]["str"], "\u{05E9}\u{05DC}\u{05D5}\u{05DD}");
    assert_eq!(text_items[4]["dir"], "rtl");
    assert_eq!(text_items[4]["actualText"], true);
}

#[test]
fn macroman_tj_text_rise_extgstate_font_and_rotation_eol() {
    let mut doc = Document::with_version("1.7");
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Times-Roman",
        "Encoding" => "MacRomanEncoding",
    });
    let f2 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
        "Encoding" => "WinAnsiEncoding",
    });
    let gs_font = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "Font" => vec![f2.into(), Object::Integer(10)],
    });
    let content = b"\
BT /F1 12 Tf 14 TL 72 740 Td (Caf) Tj <8E> Tj ( ) Tj [(a) -250 (b)] TJ (Line2) ' 0 0 (Line3) \" ET
BT /F1 12 Tf 72 680 Td (H) Tj 4 Ts (2) Tj 0 Ts (O) Tj ET
q /GSFont gs 1 0 0 1 72 640 cm BT 0 0 Td (Mono) Tj ET Q
q 0 1 -1 0 300 500 cm BT /F1 12 Tf 0 0 Td (Rot) Tj 0 -20 Td (Rot2) Tj ET Q";
    let cid = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => f1 },
                "ExtGState" => dictionary! { "GSFont" => gs_font },
            },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let json: Value = serde_json::from_slice(&raw).unwrap();
    let text = joined_text(&json);
    assert!(text.contains("Caf\u{00E9} a b\nLine2\nLine3"));
    assert!(text.contains("H2O"));
    assert!(text.contains("Mono"));
    assert!(text.contains("Rot\nRot2"));
}

// ---------------------------------------------------------------------------
// 6. Nonzero MediaBox / CropBox & Form XObject Resource Shadowing
// ---------------------------------------------------------------------------

#[test]
fn nonzero_crop_and_media_bounds_respect_text_box_option() {
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let s1 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 180 300 Td (InsideCrop) Tj ET\n".to_vec(),
    ));
    let s2 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 110 450 Td (InMediaOnly) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            // Nonzero MediaBox & CropBox origins!
            "MediaBox" => vec![100.into(), 100.into(), 500.into(), 500.into()],
            "CropBox" => vec![150.into(), 200.into(), 450.into(), 400.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => Object::Array(vec![s1.into(), s2.into()]),
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // View box clips out (110, 450)
    let view_raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let view_json: Value = serde_json::from_slice(&view_raw).unwrap();
    assert_eq!(joined_text(&view_json), "InsideCrop");

    // Media box includes both
    let media_raw = open_and_read(
        &bytes,
        page_id,
        &TextOptions {
            text_box: TextBox::Media,
            ..TextOptions::default()
        },
    );
    let media_json: Value = serde_json::from_slice(&media_raw).unwrap();
    assert_eq!(joined_text(&media_json), "InsideCrop\nInMediaOnly");
}

#[test]
fn form_xobject_shadows_same_font_name_and_size_from_parent() {
    let mut doc = Document::with_version("1.7");
    let f_helv = add_helv_winansi(&mut doc);
    let f_cour = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
        "Encoding" => "WinAnsiEncoding",
    });
    // Both parent and Form use `/F1 12 Tf`, but Form maps `/F1` to Courier!
    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 50.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 650.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f_cour } },
        },
        b"BT /F1 12 Tf 0 0 Td (FormMono) Tj ET".to_vec(),
    ));
    let cid = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (RootSans) Tj ET /Fm0 Do".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => f_helv },
                "XObject" => dictionary! { "Fm0" => form_id },
            },
            "Contents" => cid,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let json: Value = serde_json::from_slice(&raw).unwrap();
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let root_font = items[0]["fontName"].as_str().unwrap();
    let form_font = items[1]["fontName"].as_str().unwrap();
    assert_ne!(root_font, form_font);
    assert_eq!(json["styles"][root_font]["fontFamily"], "sans-serif");
    assert_eq!(json["styles"][form_font]["fontFamily"], "monospace");
}

// ---------------------------------------------------------------------------
// 7. Strict Parsing, Honest Declines, & Work Bounds (`b"null"`)
// ---------------------------------------------------------------------------

#[test]
fn declines_incomplete_ambiguous_malformed_and_invalid_nesting_streams() {
    let invalid_streams: &[&[u8]] = &[
        b"BT /F1 12 Tf 72 720 Td (Valid) Tj ET (unterminated",
        b"BT /F1 12 Tf 72 720 Td (Hi) Tj ET BOGUSOP",
        b"BT /F1 12 Tf (A) Tj",
        b"BT BT ET",
        b"ET",
        b"(A) Tj",
        b"BT q Q ET",
        b"Q",
        b"q BT /F1 12 Tf (A) Tj ET",
        b"EMC",
        b"/Span BMC BT /F1 12 Tf (A) Tj ET",
        b"BT /Span BMC /F1 12 Tf (A) Tj ET EMC",
        b"/Span BMC BT /F1 12 Tf (A) Tj EMC ET",
        b"EX",
        b"BX",
        b"BT 8 Tr /F1 12 Tf (A) Tj ET",
        b"/MissingForm Do",
        b"/MissingGS gs BT /F1 12 Tf (A) Tj ET",
    ];
    for stream in invalid_streams {
        let (bytes, page_id) = single_page_helv_pdf(stream);
        let out = open_and_read(&bytes, page_id, &TextOptions::default());
        assert_eq!(
            out,
            b"null",
            "expected b\"null\" for {:?}",
            String::from_utf8_lossy(stream)
        );
    }

    // BX..EX allows unknown operators inside compatibility sections
    let (compat_bytes, compat_page) =
        single_page_helv_pdf(b"BX BOGUSOP EX BT /F1 12 Tf 72 720 Td (Ok) Tj ET");
    let compat_out = open_and_read(&compat_bytes, compat_page, &TextOptions::default());
    let compat_json: Value = serde_json::from_slice(&compat_out).unwrap();
    assert_eq!(joined_text(&compat_json), "Ok");

    // Ambiguous multi-stream unterminated % comment -> declines
    let mut doc = Document::with_version("1.7");
    let f1 = add_helv_winansi(&mut doc);
    let s1 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 720 Td (One) Tj ET % unterminated".to_vec(),
    ));
    let s2 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 72 700 Td (Two) Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            "Contents" => Object::Array(vec![s1.into(), s2.into()]),
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut ambig_bytes = Vec::new();
    doc.save_to(&mut ambig_bytes).unwrap();
    assert_eq!(
        open_and_read(&ambig_bytes, page_id, &TextOptions::default()),
        b"null"
    );
}

#[test]
fn declines_unsupported_fonts_vertical_cmaps_and_circular_forms() {
    // Type0 Identity-V missing DescendantFonts declines cleanly, and unsupported
    // named vertical CMap declines with UnsupportedEncoding.
    {
        let mut doc = Document::with_version("1.7");
        let f_v = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Vert", "Encoding" => "Identity-V",
        });
        let cid = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf <0041> Tj ET".to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => f_v } },
                "Contents" => cid,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnsupportedFont)
        );
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null"
        );
    }

    // Predefined named vertical CMap (/90ms-RKSJ-V) missing DescendantFonts declines
    // with UnsupportedFont, while an unbundled named CMap declines with UnsupportedEncoding.
    {
        let mut doc = Document::with_version("1.7");
        let f_v = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Vert", "Encoding" => "90ms-RKSJ-V",
        });
        let cid = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf <0041> Tj ET".to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => f_v } },
                "Contents" => cid,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnsupportedFont)
        );
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null"
        );
    }

    // Unsupported named vertical CMap (/UniJIS2004-UTF8-V)
    {
        let mut doc = Document::with_version("1.7");
        let f_v = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Vert", "Encoding" => "UniJIS2004-UTF8-V",
        });
        let cid = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf <0041> Tj ET".to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => f_v } },
                "Contents" => cid,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnsupportedEncoding)
        );
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null"
        );
    }

    // Circular Form XObject
    {
        let mut doc = Document::with_version("1.7");
        let f1 = add_helv_winansi(&mut doc);
        let form_id = doc.new_object_id();
        doc.objects.insert(
            form_id,
            Object::Stream(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "Self" => form_id } },
                },
                b"/Self Do".to_vec(),
            )),
        );
        let cid = doc.add_object(Stream::new(dictionary! {}, b"/Self Do".to_vec()));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => f1 },
                    "XObject" => dictionary! { "Self" => form_id },
                },
                "Contents" => cid,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert_eq!(
            open_and_read(&bytes, page_id, &TextOptions::default()),
            b"null"
        );
    }

    // Malformed CMaps (unknown usecmap, unclosed blocks, non-CMap garbage)
    let bad_cmaps: &[&[u8]] = &[
        b"begincmap /Other usecmap endcmap",
        b"begincmap 1 beginbfchar <0001> <0041>",
        b"begincmap 1 begincodespacerange <0000> <FFFF>",
        b"begincmap 1 beginnotdefchar <0000> 0",
        b"not a cmap stream at all",
    ];
    for bad in bad_cmaps {
        assert_eq!(
            cmap::parse_to_unicode_cmap(bad, 2).unwrap_err(),
            Decline::MalformedToUnicodeCMap
        );
    }

    // Reversed bfrange is a no-op (yields empty map), and overflowing bfrange
    // fails closed on overflowing codes while preserving valid prefix codes.
    let reversed = cmap::parse_to_unicode_cmap(
        b"begincmap 1 beginbfrange <0010> <0005> <0041> endbfrange endcmap",
        2,
    )
    .unwrap();
    assert!(reversed.is_empty());
    assert_eq!(reversed.lookup(0x0010), None);

    let overflow = cmap::parse_to_unicode_cmap(
        b"begincmap 1 beginbfrange <0000> <0010> <FFF8> endbfrange endcmap",
        2,
    )
    .unwrap();
    assert_eq!(overflow.lookup(0x0000).as_deref(), Some("\u{FFF8}"));
    assert_eq!(overflow.lookup(0x0007).as_deref(), Some("\u{FFFF}"));
    assert_eq!(overflow.lookup(0x0008), None);
    assert_eq!(overflow.lookup(0x0010), None);
}

#[test]
fn enforces_bounded_json_content_glyph_operation_and_cmap_range_limits() {
    let (bytes, page_id) =
        single_page_helv_pdf(b"BT /F1 12 Tf 72 720 Td (Hello World!) Tj 0 -20 Td (Line Two) Tj ET");
    let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
    let opts = TextOptions::default();

    // BoundedPdfWriter JSON limit -> b"null"
    let json_capped = read_page_text_with_limits(
        &pdf,
        page_id,
        &opts,
        Limits {
            max_output_json_bytes: 32,
            ..Limits::PRODUCTION
        },
    )
    .unwrap();
    assert_eq!(json_capped, b"null");

    // Content bytes limit -> b"null"
    let content_capped = read_page_text_with_limits(
        &pdf,
        page_id,
        &opts,
        Limits {
            max_total_content_bytes: 16,
            ..Limits::PRODUCTION
        },
    )
    .unwrap();
    assert_eq!(content_capped, b"null");

    // Operations limit -> b"null"
    let ops_capped = read_page_text_with_limits(
        &pdf,
        page_id,
        &opts,
        Limits {
            max_operations: 3,
            ..Limits::PRODUCTION
        },
    )
    .unwrap();
    assert_eq!(ops_capped, b"null");

    // Glyphs limit -> b"null"
    let glyphs_capped = read_page_text_with_limits(
        &pdf,
        page_id,
        &opts,
        Limits {
            max_glyphs: 5,
            ..Limits::PRODUCTION
        },
    )
    .unwrap();
    assert_eq!(glyphs_capped, b"null");

    // Repeated overlapping CMap ranges bound -> BudgetExceeded
    let mut repeated_cmap =
        b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 5 beginbfrange\n"
            .to_vec();
    for _ in 0..5 {
        repeated_cmap.extend_from_slice(b"<0000> <FFFF> <0000>\n");
    }
    repeated_cmap.extend_from_slice(b"endbfrange endcmap");
    assert_eq!(
        cmap::parse_to_unicode_cmap_with_limits(&repeated_cmap, 2, 4096, 1000, 100, 4).unwrap_err(),
        Decline::BudgetExceeded
    );
}

// ---------------------------------------------------------------------------
// 8. Resilient CMap Parsing, Simple Fallbacks, Symbol Names, & Precision Guards
// ---------------------------------------------------------------------------

fn build_single_page_with_font(
    font_id: ObjectId,
    content: &[u8],
    doc: &mut Document,
) -> (Vec<u8>, ObjectId) {
    build_text_page(
        doc,
        dictionary! { "Font" => dictionary! { "F1" => font_id } },
        content,
        &[],
    )
}

fn build_text_page(
    doc: &mut Document,
    resources: Dictionary,
    content: &[u8],
    annotations: &[Object],
) -> (Vec<u8>, ObjectId) {
    let content = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let pages = doc.new_object_id();
    let page = doc.new_object_id();
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1
        }
        .into(),
    );
    let mut dictionary = dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources,
        "Contents" => content,
    };
    if !annotations.is_empty() {
        dictionary.set("Annots", annotations.to_vec());
    }
    doc.objects.insert(page, dictionary.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page)
}

#[test]
fn cmap_tolerates_missing_bad_mixed_codespaces_cid_sections_notdef_and_trailing_tokens() {
    // 1. Type0 with mixed/reversed/4-byte codespaces, notdef sections, cidchar/cidrange,
    //    integer bfrange, literal string bfchar, odd-nibble hex, and stray tokens after endcmap.
    let cmap = b"begincmap
3 begincodespacerange
<00> <FF>
<FFFF> <0000>
<00000000> <0000FFFF>
endcodespacerange
1 beginnotdefchar <0000> 0 endnotdefchar
1 beginnotdefrange <0000> <0000> 0 endnotdefrange
1 begincidchar <0001> 65 endcidchar
1 begincidrange <0002> <0004> 66 endcidrange
2 beginbfrange
<0020> <0010> <0041>
<0005> <0006> 69
endbfrange
3 beginbfchar
<07> (\\000G)
<00000008> <48>
<0009> <041>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop > stray";
    let mut doc = Document::with_version("1.7");
    let f1 = add_type0_identity_h(&mut doc, "ResilientCID", 600, vec![], cmap);
    let (bytes, page_id) = build_single_page_with_font(
        f1,
        b"BT /F1 12 Tf 72 720 Td <000100020003000400050006000700080009> Tj ET",
        &mut doc,
    );
    let raw = open_and_read(&bytes, page_id, &TextOptions::default());
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "ABCDEFGH\u{0410}");

    // 2. Simple TrueType font with 2-byte /ToUnicode codespace & entries (<0000> <FFFF>).
    let mut doc2 = Document::with_version("1.7");
    let cmap2 = doc2.add_object(Stream::new(
        dictionary! {},
        b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 2 beginbfchar <0001> <0048> <0002> <0069> endbfchar 1 beginbfrange <0041> <0043> <0041> endbfrange endcmap".to_vec(),
    ));
    let f2 = doc2.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "CustomTT",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "ToUnicode" => cmap2,
    });
    let (bytes2, page_id2) =
        build_single_page_with_font(f2, b"BT /F1 12 Tf 72 720 Td <0102414243> Tj ET", &mut doc2);
    let raw2 = open_and_read(&bytes2, page_id2, &TextOptions::default());
    let json2: Value = serde_json::from_slice(&raw2).unwrap();
    assert_eq!(joined_text(&json2), "HiABC");
}

#[test]
fn cmap_invalid_surrogates_empty_dst_and_overflow_do_not_poison_unused_codes_but_fail_if_drawn() {
    let cmap = b"begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
1 beginbfrange
<0010> <FFFF> <0041>
endbfrange
4 beginbfchar
<0001> <004F>
<0012> <D800>
<0013> <DC00>
<0014> <>
endbfchar
endcmap";
    let parsed = cmap::parse_to_unicode_cmap(cmap, 2).unwrap();
    assert_eq!(parsed.lookup(0x0001).as_deref(), Some("O"));
    assert_eq!(parsed.lookup(0x0010).as_deref(), Some("A"));
    assert_eq!(parsed.lookup(0x0011).as_deref(), Some("B"));
    // Later invalid/empty bfchar must shadow earlier bfrange and fail closed on lookup.
    assert_eq!(parsed.lookup(0x0012), None);
    assert_eq!(parsed.lookup(0x0013), None);
    assert_eq!(parsed.lookup(0x0014), None);
    // Overflowing tail of bfrange must fail closed on lookup.
    assert_eq!(parsed.lookup(0xFFFF), None);

    // Drawing only valid codes succeeds cleanly.
    let mut doc_ok = Document::with_version("1.7");
    let f_ok = add_type0_identity_h(&mut doc_ok, "SurrOK", 600, vec![], cmap);
    let (bytes_ok, page_ok) = build_single_page_with_font(
        f_ok,
        b"BT /F1 12 Tf 72 720 Td <000100100011> Tj ET",
        &mut doc_ok,
    );
    let json_ok: Value =
        serde_json::from_slice(&open_and_read(&bytes_ok, page_ok, &TextOptions::default()))
            .unwrap();
    assert_eq!(joined_text(&json_ok), "OAB");

    // Drawing a lone surrogate, empty dst <>, or overflowing code declines as UnmappedCharacterCode.
    for drawn in [
        b"<00010012>".as_slice(),
        b"<00010013>",
        b"<00010014>",
        b"<0001FFFF>",
    ] {
        let mut doc_bad = Document::with_version("1.7");
        let f_bad = add_type0_identity_h(&mut doc_bad, "SurrBad", 600, vec![], cmap);
        let content = [b"BT /F1 12 Tf 72 720 Td ".as_slice(), drawn, b" Tj ET"].concat();
        let (bytes_bad, page_bad) = build_single_page_with_font(f_bad, &content, &mut doc_bad);
        let pdf = SourcePdf::open_plaintext(bytes_bad.as_slice(), bytes_bad.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_bad, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnmappedCharacterCode)
        );
    }
}

#[test]
fn tounicode_identity_name_usecmap_and_empty_stream_handling() {
    // 1. /ToUnicode /Identity-H (Name)
    let mut doc = Document::with_version("1.7");
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "IdName",
        "DW" => 600,
    });
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "IdName",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => "Identity-H",
    });
    let (bytes, page_id) =
        build_single_page_with_font(f1, b"BT /F1 12 Tf 72 720 Td <00480069> Tj ET", &mut doc);
    let json: Value =
        serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default())).unwrap();
    assert_eq!(joined_text(&json), "Hi");

    // 2. /Identity-H usecmap + bfchar override
    let mut doc2 = Document::with_version("1.7");
    let f2 = add_type0_identity_h(
        &mut doc2,
        "IdUseCMap",
        600,
        vec![],
        b"begincmap /Identity-H usecmap 1 beginbfchar <0001> <005A> endbfchar endcmap",
    );
    let (bytes2, page_id2) = build_single_page_with_font(
        f2,
        b"BT /F1 12 Tf 72 720 Td <004800690001> Tj ET",
        &mut doc2,
    );
    let json2: Value =
        serde_json::from_slice(&open_and_read(&bytes2, page_id2, &TextOptions::default())).unwrap();
    assert_eq!(joined_text(&json2), "HiZ");

    // 3. Empty /ToUnicode stream on Simple font with /Encoding falls back to /Encoding.
    let mut doc3 = Document::with_version("1.7");
    let empty_cmap = doc3.add_object(Stream::new(dictionary! {}, b"% comment only".to_vec()));
    let f3 = doc3.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
        "ToUnicode" => empty_cmap,
    });
    let (bytes3, page_id3) =
        build_single_page_with_font(f3, b"BT /F1 12 Tf 72 720 Td (Hello) Tj ET", &mut doc3);
    let json3: Value =
        serde_json::from_slice(&open_and_read(&bytes3, page_id3, &TextOptions::default())).unwrap();
    assert_eq!(joined_text(&json3), "Hello");

    // 4. Empty /ToUnicode stream on Type0 declines honestly as UnsupportedEncoding.
    let mut doc4 = Document::with_version("1.7");
    let f4 = add_type0_identity_h(&mut doc4, "EmptyType0", 600, vec![], b"% empty");
    let (bytes4, page_id4) =
        build_single_page_with_font(f4, b"BT /F1 12 Tf 72 720 Td <0041> Tj ET", &mut doc4);
    let pdf4 = SourcePdf::open_plaintext(bytes4.as_slice(), bytes4.len() as u64).unwrap();
    assert_eq!(
        extract_page_content(&pdf4, page_id4, &TextOptions::default(), Limits::PRODUCTION),
        Err(Decline::UnsupportedEncoding)
    );
}

#[test]
fn simple_symbol_macexpert_unembedded_fallback_and_identity_differences() {
    // 1. Unembedded Symbol font (with no /Encoding and with /Encoding /WinAnsiEncoding ignored)
    let mut doc = Document::with_version("1.7");
    let f_sym = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Symbol",
        "Encoding" => "WinAnsiEncoding",
    });
    let (bytes, page_id) = build_single_page_with_font(
        f_sym,
        b"BT /F1 12 Tf 72 720 Td (abgj) Tj <A8A9B1> Tj ET",
        &mut doc,
    );
    let json: Value =
        serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default())).unwrap();
    assert_eq!(
        joined_text(&json),
        "\u{03B1}\u{03B2}\u{03B3}\u{03D5}\u{2666}\u{2665}\u{00B1}"
    );

    // 2. MacExpertEncoding
    let mut doc2 = Document::with_version("1.7");
    let f_me = doc2.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "MinionExpert",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "Encoding" => "MacExpertEncoding",
    });
    let (bytes2, page_id2) = build_single_page_with_font(
        f_me,
        b"BT /F1 12 Tf 72 720 Td <5657582C2E> Tj ET",
        &mut doc2,
    );
    let json2: Value =
        serde_json::from_slice(&open_and_read(&bytes2, page_id2, &TextOptions::default())).unwrap();
    assert_eq!(joined_text(&json2), "fffifl,.");

    // 3. Unembedded TrueType fallback (Flags=0 -> WinAnsi, no Flags -> Standard) & /Differences without /BaseEncoding
    let mut doc3 = Document::with_version("1.7");
    let fd_zero = doc3.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ArialMT",
        "Flags" => 0,
    });
    let f_tt = doc3.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ArialMT",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "FontDescriptor" => fd_zero,
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![Object::Integer(1), Object::Name(b"fi".to_vec())],
        },
    });
    let (bytes3, page_id3) =
        build_single_page_with_font(f_tt, b"BT /F1 12 Tf 72 720 Td <012780> Tj ET", &mut doc3);
    let json3: Value =
        serde_json::from_slice(&open_and_read(&bytes3, page_id3, &TextOptions::default())).unwrap();
    assert_eq!(joined_text(&json3), "fi'\u{20AC}");

    // 4. Symbol/math /Differences overrides, .notdef preserving BaseEncoding, and identity Gxx/Cnnn
    let mut doc4 = Document::with_version("1.7");
    let f_diff = doc4.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => vec![
                Object::Integer(1),
                Object::Name(b"phi1".to_vec()),
                Object::Name(b"planckover2pi".to_vec()),
                Object::Name(b"arrowhookleft".to_vec()),
                Object::Name(b"diamond".to_vec()),
                Object::Name(b"heart".to_vec()),
                Object::Name(b"bardbl".to_vec()),
                Object::Name(b"circlecopyrt".to_vec()),
                Object::Name(b"f_h".to_vec()),
                Object::Integer(65),
                Object::Name(b".notdef".to_vec()),
                Object::Name(b"B".to_vec()),
                Object::Name(b"G43".to_vec()),
                Object::Name(b"C068".to_vec()),
            ],
        },
    });
    let (bytes4, page_id4) = build_single_page_with_font(
        f_diff,
        b"BT /F1 12 Tf 72 720 Td <010203040506070841424344> Tj ET",
        &mut doc4,
    );
    let json4: Value =
        serde_json::from_slice(&open_and_read(&bytes4, page_id4, &TextOptions::default())).unwrap();
    assert_eq!(
        joined_text(&json4),
        "\u{03D5}\u{210F}\u{21AA}\u{2666}\u{2665}\u{2016}\u{00A9}fhABCD"
    );
}

#[test]
fn declines_guessed_text_on_embedded_without_encoding_mismatched_gid_diffs_and_zapfdingbats() {
    // 1. Embedded simple font without /Encoding or /ToUnicode -> UnsupportedEncoding
    let mut doc = Document::with_version("1.7");
    let ff = doc.add_object(Stream::new(dictionary! {}, b"dummy".to_vec()));
    let fd = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ABCDEF+Custom",
        "Flags" => 32,
        "FontFile2" => ff,
    });
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "ABCDEF+Custom",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "FontDescriptor" => fd,
    });
    let (bytes, page_id) =
        build_single_page_with_font(f1, b"BT /F1 12 Tf 72 720 Td (ABC) Tj ET", &mut doc);
    let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
    assert_eq!(
        extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
        Err(Decline::UnsupportedEncoding)
    );

    // 2. Mismatched Gxx difference (code 65 -> /G01, or unmapped code 1 -> /G01) -> UnmappedCharacterCode
    let mut doc2 = Document::with_version("1.7");
    let f2 = doc2.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "FirstChar" => 0,
        "LastChar" => 255,
        "Widths" => vec![Object::Integer(500); 256],
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => vec![Object::Integer(65), Object::Name(b"G01".to_vec())],
        },
    });
    let (bytes2, page_id2) =
        build_single_page_with_font(f2, b"BT /F1 12 Tf 72 720 Td (A) Tj ET", &mut doc2);
    let pdf2 = SourcePdf::open_plaintext(bytes2.as_slice(), bytes2.len() as u64).unwrap();
    assert_eq!(
        extract_page_content(&pdf2, page_id2, &TextOptions::default(), Limits::PRODUCTION),
        Err(Decline::UnmappedCharacterCode)
    );

    // 3. Unembedded ZapfDingbats without /ToUnicode stays declined (PDF.js falls back to raw ASCII)
    let mut doc3 = Document::with_version("1.7");
    let f3 = doc3.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ZapfDingbats",
    });
    let (bytes3, page_id3) =
        build_single_page_with_font(f3, b"BT /F1 12 Tf 72 720 Td <3334> Tj ET", &mut doc3);
    let pdf3 = SourcePdf::open_plaintext(bytes3.as_slice(), bytes3.len() as u64).unwrap();
    assert_eq!(
        extract_page_content(&pdf3, page_id3, &TextOptions::default(), Limits::PRODUCTION),
        Err(Decline::UnsupportedEncoding)
    );
}

const VERTICAL_TEST_TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /VertTest def /CMapType 2 def
1 begincodespacerange <0000> <ffff> endcodespacerange
8 beginbfchar
<0001> <65e5>
<0002> <672c>
<0003> <8a9e>
<0004> <6587>
<0020> <0020>
<0005> <05e9>
<0006> <05dc>
<0007> <05d5>
endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end";

fn add_vertical_type0_font(
    doc: &mut Document,
    encoding: Object,
    dw2: Option<Vec<Object>>,
    w2: Option<Vec<Object>>,
    to_unicode_bytes: &[u8],
) -> ObjectId {
    let mut cid_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType0",
        "BaseFont" => "HeiseiMin-W3",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Japan1"),
            "Supplement" => 5,
        },
        "DW" => 1000,
    };
    if let Some(dw2) = dw2 {
        cid_dict.set("DW2", Object::Array(dw2));
    }
    if let Some(w2) = w2 {
        cid_dict.set("W2", Object::Array(w2));
    }
    let cid_id = doc.add_object(cid_dict);
    let to_unicode_id = doc.add_object(Stream::new(dictionary! {}, to_unicode_bytes.to_vec()));
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "HeiseiMin-W3",
        "Encoding" => encoding,
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => to_unicode_id,
    })
}

fn single_page_vertical_pdf(
    stream: &[u8],
    encoding: Object,
    dw2: Option<Vec<Object>>,
    w2: Option<Vec<Object>>,
    to_unicode_bytes: &[u8],
    crop_box: Option<[i64; 4]>,
) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let font_id = add_vertical_type0_font(&mut doc, encoding, dw2, w2, to_unicode_bytes);
    let content_id = doc.add_object(Stream::new(dictionary! {}, stream.to_vec()));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content_id,
    };
    if let Some([x1, y1, x2, y2]) = crop_box {
        page_dict.set("CropBox", vec![x1.into(), y1.into(), x2.into(), y2.into()]);
    }
    doc.objects.insert(page_id, Object::Dictionary(page_dict));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page_id)
}

#[test]
fn extracts_public_vertical_and_mixed_vertical_fixtures_via_op54() {
    let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/browser/search");

    // 1. vertical.pdf (via range-backed op54 read_viewer_data)
    let vertical_bytes = std::fs::read(fixtures_dir.join("vertical.pdf")).unwrap();
    let req = serde_json::json!({
        "kind": "text",
        "pageNumber": 1,
        "options": {
            "includeMarkedContent": false,
            "disableNormalization": false,
            "textBox": "view",
            "applyActualText": false,
            "includeAnnotationText": false
        }
    })
    .to_string();
    let op54_raw = crate::pdf_source::read_viewer_data(
        vertical_bytes.as_slice(),
        vertical_bytes.len() as u64,
        req.as_bytes(),
    )
    .unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&op54_raw).unwrap();
    assert_eq!(envelope["kind"], "text");
    let vjson = &envelope["content"];
    let vitems = vjson["items"].as_array().unwrap();
    assert_eq!(vitems.len(), 1);
    assert_eq!(vitems[0]["str"], "日本語文");
    assert_eq!(vitems[0]["dir"], "ttb");
    assert!((vitems[0]["width"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((vitems[0]["height"].as_f64().unwrap() - 80.0).abs() < 1e-6);
    assert_eq!(vitems[0]["hasEOL"], false);
    let vtrm = vitems[0]["transform"].as_array().unwrap();
    let vtrm_f: Vec<f64> = vtrm.iter().map(|n| n.as_f64().unwrap()).collect();
    assert_eq!(vtrm_f, vec![20.0, 0.0, 0.0, 20.0, 200.0, 700.0]);
    let vfont = vitems[0]["fontName"].as_str().unwrap();
    assert_eq!(vjson["styles"][vfont]["vertical"], true);

    // 2. mixed-vertical.pdf (via range-backed op54 read_viewer_data)
    let mixed_bytes = std::fs::read(fixtures_dir.join("mixed-vertical.pdf")).unwrap();
    let op54_mixed = crate::pdf_source::read_viewer_data(
        mixed_bytes.as_slice(),
        mixed_bytes.len() as u64,
        req.as_bytes(),
    )
    .unwrap();
    let menv: serde_json::Value = serde_json::from_slice(&op54_mixed).unwrap();
    assert_eq!(menv["kind"], "text");
    let mjson = &menv["content"];
    let mitems = mjson["items"].as_array().unwrap();
    assert_eq!(mitems.len(), 2);
    assert_eq!(mitems[0]["str"], "日本語文");
    assert_eq!(mitems[0]["dir"], "ttb");
    assert!((mitems[0]["width"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((mitems[0]["height"].as_f64().unwrap() - 80.0).abs() < 1e-6);
    assert_eq!(mitems[0]["hasEOL"], false);
    assert_eq!(
        mjson["styles"][mitems[0]["fontName"].as_str().unwrap()]["vertical"],
        true
    );

    assert_eq!(mitems[1]["str"], "horizontal");
    assert_eq!(mitems[1]["dir"], "ltr");
    assert!((mitems[1]["width"].as_f64().unwrap() - 86.7).abs() < 0.05);
    assert!((mitems[1]["height"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert_eq!(mitems[1]["hasEOL"], false);
    assert_eq!(
        mjson["styles"][mitems[1]["fontName"].as_str().unwrap()]["vertical"],
        false
    );
}

#[test]
fn vertical_dw2_w2_defaults_and_wmode1_embedded_cmaps() {
    // 1. Default DW2 ([880 -1000] when omitted)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <00010002> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["str"], "日本");
    assert_eq!(items[0]["dir"], "ttb");
    assert!((items[0]["width"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((items[0]["height"].as_f64().unwrap() - 40.0).abs() < 1e-6);

    // 2. Custom DW2 + W2 (array form + range form)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <0001000200030004> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        Some(vec![900.into(), (-1200).into()]),
        Some(vec![
            1.into(),
            Object::Array(vec![
                (-600).into(),
                500.into(),
                880.into(),
                (-800).into(),
                500.into(),
                880.into(),
            ]),
            3.into(),
            3.into(),
            (-1500).into(),
            500.into(),
            880.into(),
        ]),
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["str"], "日本語文");
    // (600 + 800 + 1500 + 1200) * 20 / 1000 = 82
    assert!((items[0]["height"].as_f64().unwrap() - 82.0).abs() < 1e-6);

    // 3. Embedded WMode=1 CMap stream with cidchar + cidrange + notdefrange + W2 keyed by CID
    let cmap_body = b"/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 5 >> def
/CMapName /CustomVert def
/CMapType 1 def
/WMode 1 def
1 begincodespacerange <0000> <ffff> endcodespacerange
1 beginnotdefrange <0000> <0000> 0 endnotdefrange
1 begincidchar <0001> 10 endcidchar
1 begincidrange <0002> <0004> 20 endcidrange
endcmap CMapName currentdict /CMap defineresource pop end end";
    let mut doc = Document::with_version("1.7");
    let cmap_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "CMap",
            "CMapName" => "CustomVert",
            "WMode" => 1,
        },
        cmap_body.to_vec(),
    ));
    let font_id = add_vertical_type0_font(
        &mut doc,
        Object::Reference(cmap_id),
        Some(vec![880.into(), (-1000).into()]),
        Some(vec![
            10.into(),
            Object::Array(vec![(-500).into(), 500.into(), 880.into()]),
            20.into(),
            21.into(),
            (-1500).into(),
            500.into(),
            880.into(),
        ]),
        VERTICAL_TEST_TO_UNICODE,
    );
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <000100020003> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["str"], "日本語");
    assert_eq!(items[0]["dir"], "ttb");
    // (500 + 1500 + 1500) * 20 / 1000 = 70
    assert!((items[0]["height"].as_f64().unwrap() - 70.0).abs() < 1e-6);
    assert_eq!(
        json["styles"][items[0]["fontName"].as_str().unwrap()]["vertical"],
        true
    );

    // 4. Embedded 1-byte WMode=1 CMap stream with Tc and Tw
    let cmap_1b = b"/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CMapName /CustomVert1B def
/WMode 1 def
1 begincodespacerange <00> <ff> endcodespacerange
1 begincidrange <01> <20> 1 endcidrange
endcmap end end";
    let to_uni_1b = b"/CIDInit /ProcSet findresource begin
12 dict begin begincmap
1 begincodespacerange <00> <ff> endcodespacerange
3 beginbfchar <01> <65e5> <02> <672c> <20> <0020> endbfchar
endcmap end end";
    let mut doc = Document::with_version("1.7");
    let cmap_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "CMap", "WMode" => 1 },
        cmap_1b.to_vec(),
    ));
    let font_id =
        add_vertical_type0_font(&mut doc, Object::Reference(cmap_id), None, None, to_uni_1b);
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 20 Tf -5 Tc 8 Tw 1 0 0 1 200 700 Tm <012002> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["str"], "日");
    assert_eq!(items[1]["str"], " ");
    assert_eq!(items[1]["dir"], "ltr");
    assert!((items[1]["width"].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((items[1]["height"].as_f64().unwrap() - 38.0).abs() < 1e-6);
    assert_eq!(items[2]["str"], "本");
    assert!((items[2]["transform"][5].as_f64().unwrap() - 642.0).abs() < 1e-6);
}

#[test]
fn vertical_spacing_eol_clipping_rotation_direction_and_mixed_paths() {
    // 1. TJ spacing: in-flow space (+300), wide standalone space (+900), upward kerning (-50)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm [<0001> 300 <0002> 900 <0003> -50 <0004>] TJ ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["str"], "日 本");
    assert_eq!(items[0]["dir"], "ttb");
    assert!((items[0]["height"].as_f64().unwrap() - 46.0).abs() < 1e-6);
    assert_eq!(items[1]["str"], " ");
    assert_eq!(items[1]["dir"], "ltr");
    assert!((items[1]["width"].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((items[1]["height"].as_f64().unwrap() - 18.0).abs() < 1e-6);
    assert_eq!(items[2]["str"], "語文");
    assert!((items[2]["height"].as_f64().unwrap() - 39.0).abs() < 1e-6);

    // 2. Multi-column EOL (|dx| > width) and column shift flush (0.25*width < |dx| <= width)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 300 700 Tm <00010002> Tj -30 0 Td <00030004> Tj -8 -40 Td <0001> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["str"], "日本");
    assert_eq!(items[0]["hasEOL"], true);
    assert_eq!(items[1]["str"], "語文");
    assert_eq!(items[1]["hasEOL"], false);
    assert_eq!(items[2]["str"], "日");
    assert_eq!(items[2]["hasEOL"], false);

    // 3. View clipping (CropBox vs MediaBox)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 420 Tm <0001> Tj 1 0 0 1 200 419 Tm <0002> Tj 1 0 0 1 200 600 Tm <0003> Tj 1 0 0 1 200 601 Tm <0004> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        Some([100, 400, 300, 600]),
    );
    let view_json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    let view_strs: Vec<&str> = view_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["str"].as_str().unwrap())
        .collect();
    assert_eq!(view_strs, vec!["日", "語"]);
    let media_json = open_and_read_json(
        &bytes,
        page_id,
        &TextOptions {
            text_box: TextBox::Media,
            ..TextOptions::default()
        },
    );
    let media_joined: String = media_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["str"].as_str().unwrap())
        .collect();
    assert_eq!(media_joined, "日本語文");

    // 4. Rotations (90, 180, 270, 45) matching PDF.js
    for (stream, expected_strs) in [
        (
            b"q 0 1 -1 0 300 100 cm BT /F1 20 Tf 1 0 0 1 0 0 Tm [<0001> 300 <0002> 900 <0003>] TJ -30 0 Td <0004> Tj ET Q".as_slice(),
            vec![("日", false), ("本", false), ("語", true), ("文", false)],
        ),
        (
            b"q -1 0 0 -1 400 400 cm BT /F1 20 Tf 1 0 0 1 0 0 Tm [<0001> 300 <0002> 900 <0003>] TJ -30 0 Td <0004> Tj ET Q".as_slice(),
            vec![("日 本", false), (" ", false), ("語", true), ("文", false)],
        ),
        (
            b"q 0 -1 1 0 100 500 cm BT /F1 20 Tf 1 0 0 1 0 0 Tm [<0001> 300 <0002> 900 <0003>] TJ -30 0 Td <0004> Tj ET Q".as_slice(),
            vec![("日", false), ("本", false), ("語", true), ("文", false)],
        ),
        (
            b"BT /F1 20 Tf 0.70710678 0.70710678 -0.70710678 0.70710678 300 500 Tm [<0001> 300 <0002> 900 <0003>] TJ -30 0 Td <0004> Tj ET".as_slice(),
            vec![("日 本", false), (" ", false), ("語", true), ("文", false)],
        ),
    ] {
        let (bytes, page_id) = single_page_vertical_pdf(
            stream,
            Object::Name(b"Identity-V".to_vec()),
            None,
            None,
            VERTICAL_TEST_TO_UNICODE,
            None,
        );
        let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
        let actual: Vec<(&str, bool)> = json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (i["str"].as_str().unwrap(), i["hasEOL"].as_bool().unwrap()))
            .collect();
        assert_eq!(actual, expected_strs);
    }

    // 5. RTL characters in vertical mode stay logical order with dir="ttb"
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <000500060007> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    assert_eq!(json["items"][0]["str"], "שלו");
    assert_eq!(json["items"][0]["dir"], "ttb");

    // 6. MarkedContent + ActualText + Form XObject + same-BaseFont H->V flush
    let mut doc = Document::with_version("1.7");
    let f_vert = add_vertical_type0_font(
        &mut doc,
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
    );
    let f_horiz = add_vertical_type0_font(
        &mut doc,
        Object::Name(b"Identity-H".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
    );
    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 100.into(), 0.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FV" => f_vert } },
        },
        b"BT /FV 20 Tf 1 0 0 1 50 600 Tm /Span << /ActualText (FormVert) >> BDC <00010002> Tj EMC ET"
            .to_vec(),
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /FH 20 Tf 1 0 0 1 200 700 Tm <0001> Tj /FV 20 Tf <0002> Tj ET /Fm1 Do".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "FH" => f_horiz, "FV" => f_vert },
                "XObject" => dictionary! { "Fm1" => form_id },
            },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let json = open_and_read_json(
        &bytes,
        page_id,
        &TextOptions {
            include_marked_content: true,
            apply_actual_text: true,
            ..TextOptions::default()
        },
    );
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["str"], "日");
    assert_eq!(items[0]["dir"], "ltr");
    assert_eq!(items[1]["str"], "本");
    assert_eq!(items[1]["dir"], "ttb");
    assert_eq!(items[2]["type"], "beginMarkedContentProps");
    assert_eq!(items[3]["str"], "FormVert");
    assert_eq!(items[3]["dir"], "ttb");
    assert_eq!(items[3]["actualText"], true);
    assert!((items[3]["transform"][4].as_f64().unwrap() - 150.0).abs() < 1e-6);
    assert!((items[3]["height"].as_f64().unwrap() - 40.0).abs() < 1e-6);
    assert_eq!(items[4]["type"], "endMarkedContent");
}

#[test]
fn vertical_fail_closed_guards() {
    // Malformed DW2 (length 1)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <0001> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        Some(vec![880.into()]),
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Malformed W2 (array not multiple of 3)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <0001> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        Some(vec![
            1.into(),
            Object::Array(vec![(-500).into(), 500.into()]),
        ]),
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Malformed W2 (reversed range)
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <0001> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        Some(vec![
            5.into(),
            2.into(),
            (-500).into(),
            500.into(),
            880.into(),
        ]),
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Dict WMode=1 disagrees with body omitting WMode (default 0) -> fail closed
    let cmap_dict_only = b"begincmap 1 begincodespacerange <0000> <ffff> endcodespacerange 1 begincidrange <0001> <0004> 1 endcidrange endcmap";
    let mut doc = Document::with_version("1.7");
    let cmap_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "CMap", "WMode" => 1 },
        cmap_dict_only.to_vec(),
    ));
    let font_id = add_vertical_type0_font(
        &mut doc,
        Object::Reference(cmap_id),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
    );
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <0001> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Odd-byte string in Identity-V fails closed
    let (bytes, page_id) = single_page_vertical_pdf(
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <000102> Tj ET",
        Object::Name(b"Identity-V".to_vec()),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
        None,
    );
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Mixed 1-byte and 2-byte codespace in encoding CMap fails closed
    let cmap_mixed = b"begincmap /WMode 1 def 2 begincodespacerange <00> <7f> <8140> <9ffc> endcodespacerange 1 begincidchar <01> 1 endcidchar endcmap";
    let mut doc = Document::with_version("1.7");
    let cmap_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "CMap", "WMode" => 1 },
        cmap_mixed.to_vec(),
    ));
    let font_id = add_vertical_type0_font(
        &mut doc,
        Object::Reference(cmap_id),
        None,
        None,
        VERTICAL_TEST_TO_UNICODE,
    );
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 20 Tf 1 0 0 1 200 700 Tm <01> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    assert_eq!(
        open_and_read(&bytes, page_id, &TextOptions::default()),
        b"null"
    );

    // Embedded WMode=0 horizontal CMap stream works with CID-keyed /W and vertical=false
    let cmap_wmode0 = b"begincmap /WMode 0 def 1 begincodespacerange <0000> <ffff> endcodespacerange 1 begincidchar <0001> 10 endcidchar 1 begincidchar <0002> 11 endcidchar endcmap";
    let mut doc = Document::with_version("1.7");
    let cmap_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "CMap", "WMode" => 0 },
        cmap_wmode0.to_vec(),
    ));
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType0",
        "BaseFont" => "HeiseiMin-W3",
        "DW" => 1000,
        "W" => vec![10.into(), Object::Array(vec![600.into(), 800.into()])],
    });
    let to_uni_id = doc.add_object(Stream::new(
        dictionary! {},
        VERTICAL_TEST_TO_UNICODE.to_vec(),
    ));
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "HeiseiMin-W3",
        "Encoding" => cmap_id,
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => to_uni_id,
    });
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 20 Tf 1 0 0 1 100 700 Tm <00010002> Tj ET".to_vec(),
    ));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let json = open_and_read_json(&bytes, page_id, &TextOptions::default());
    assert_eq!(json["items"][0]["str"], "日本");
    assert_eq!(json["items"][0]["dir"], "ltr");
    // (600 + 800) * 20 / 1000 = 28
    assert!((json["items"][0]["width"].as_f64().unwrap() - 28.0).abs() < 1e-6);
    assert!((json["items"][0]["height"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert_eq!(
        json["styles"][json["items"][0]["fontName"].as_str().unwrap()]["vertical"],
        false
    );
}

// ---------------------------------------------------------------------------
// 7. Predefined CJK Type0 Encoding CMaps & CIDSystemInfo without /ToUnicode
// ---------------------------------------------------------------------------

struct CjkType0TestSpec<'a> {
    base_font: &'a str,
    cid_subtype: &'a str,
    encoding: Object,
    cid_system_info: Option<(&'a str, &'a str, i64)>,
    dw: Option<i64>,
    w: Option<Vec<Object>>,
    dw2: Option<Vec<Object>>,
    w2: Option<Vec<Object>>,
    to_unicode: Option<&'a [u8]>,
    descriptor: Option<Dictionary>,
    content_stream: &'a [u8],
}

impl<'a> CjkType0TestSpec<'a> {
    fn new(
        base_font: &'a str,
        encoding: &'a [u8],
        cid_system_info: Option<(&'a str, &'a str, i64)>,
        content_stream: &'a [u8],
    ) -> Self {
        Self {
            base_font,
            cid_subtype: "CIDFontType0",
            encoding: Object::Name(encoding.to_vec()),
            cid_system_info,
            dw: Some(1000),
            w: None,
            dw2: None,
            w2: None,
            to_unicode: None,
            descriptor: None,
            content_stream,
        }
    }
}

fn build_cjk_type0_single_page_pdf(spec: CjkType0TestSpec<'_>) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let mut cid_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => spec.cid_subtype,
        "BaseFont" => spec.base_font,
    };
    if let Some((registry, ordering, supplement)) = spec.cid_system_info {
        cid_dict.set(
            "CIDSystemInfo",
            dictionary! {
                "Registry" => Object::string_literal(registry),
                "Ordering" => Object::string_literal(ordering),
                "Supplement" => supplement,
            },
        );
    }
    if let Some(dw_val) = spec.dw {
        cid_dict.set("DW", dw_val);
    }
    if let Some(w_val) = spec.w {
        cid_dict.set("W", w_val);
    }
    if let Some(dw2_val) = spec.dw2 {
        cid_dict.set("DW2", dw2_val);
    }
    if let Some(w2_val) = spec.w2 {
        cid_dict.set("W2", w2_val);
    }
    if let Some(desc) = spec.descriptor {
        let desc_id = doc.add_object(desc);
        cid_dict.set("FontDescriptor", desc_id);
    }
    let cid_id = doc.add_object(cid_dict);
    let mut type0_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => spec.base_font,
        "Encoding" => spec.encoding,
        "DescendantFonts" => vec![cid_id.into()],
    };
    if let Some(tu_bytes) = spec.to_unicode {
        let tu_id = doc.add_object(Stream::new(dictionary! {}, tu_bytes.to_vec()));
        type0_dict.set("ToUnicode", tu_id);
    }
    let cjk_font_id = doc.add_object(type0_dict);
    let latin_font_id = add_helv_winansi(&mut doc);
    let content_id = doc.add_object(Stream::new(dictionary! {}, spec.content_stream.to_vec()));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        ),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "FCjk" => cjk_font_id, "FLatin" => latin_font_id },
            },
            "Contents" => content_id,
        }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page_id)
}

#[test]
fn predefined_cjk_cmap_catalog_validates_all_59_bundled_encodings() {
    use super::cjk_cmap::{
        is_predefined_cjk_encoding_name, AdobeCjkCollection, PredefinedCjkCMap,
        ALL_PREDEFINED_CJK_ENCODING_NAMES,
    };

    assert_eq!(ALL_PREDEFINED_CJK_ENCODING_NAMES.len(), 59);
    for &name in ALL_PREDEFINED_CJK_ENCODING_NAMES {
        assert!(
            is_predefined_cjk_encoding_name(name),
            "expected predefined encoding: {}",
            String::from_utf8_lossy(name)
        );
        let cmap = PredefinedCjkCMap::load(name).unwrap_or_else(|| {
            panic!(
                "failed to load predefined CMap: {}",
                String::from_utf8_lossy(name)
            )
        });
        let expected_vertical = name == b"V" || name.ends_with(b"-V");
        assert_eq!(
            cmap.is_vertical(),
            expected_vertical,
            "writing mode mismatch for {}",
            String::from_utf8_lossy(name)
        );
    }

    // Non-encoding / unsupported names must be rejected.
    for rejected in [
        b"Identity-H".as_slice(),
        b"Identity-V",
        b"Adobe-GB1-UCS2",
        b"Adobe-CNS1-UCS2",
        b"Adobe-Japan1-UCS2",
        b"Adobe-Korea1-UCS2",
        b"UniJIS2004-UTF8-H",
        b"Unknown-CMap-H",
    ] {
        assert!(!is_predefined_cjk_encoding_name(rejected));
        assert!(PredefinedCjkCMap::load(rejected).is_none());
    }

    // All 4 Adobe CJK UCS2 reverse maps decode standard CIDs cleanly.
    assert_eq!(
        AdobeCjkCollection::Gb1.lookup_unicode(34).as_deref(),
        Some("A")
    );
    assert_eq!(
        AdobeCjkCollection::Cns1.lookup_unicode(34).as_deref(),
        Some("A")
    );
    assert_eq!(
        AdobeCjkCollection::Japan1.lookup_unicode(34).as_deref(),
        Some("A")
    );
    assert_eq!(
        AdobeCjkCollection::Korea1.lookup_unicode(34).as_deref(),
        Some("A")
    );
}

#[test]
fn non_embedded_unigb_ucs2_h_fixture_matches_search_widths_mixed_text_and_ocr_probes() {
    // Mirrors `tests/e2e/electron/helpers/fixtures.ts` `buildNonEmbeddedCjkSearchFixtureBytes()`
    let descriptor = dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "STSong-Light",
        "Flags" => 6,
        "FontBBox" => vec![(-25).into(), (-254).into(), 1000.into(), 880.into()],
        "ItalicAngle" => 0,
        "Ascent" => 880,
        "Descent" => -120,
        "CapHeight" => 880,
        "StemV" => 93,
    };
    let mut fixture_spec = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 36 Tf 72 700 Td <4E2D658768C07D22> Tj ET",
    );
    fixture_spec.descriptor = Some(descriptor);
    let (bytes, _page_id) = build_cjk_type0_single_page_pdf(fixture_spec);

    // Exercise range-backed sparse loader (`load_viewer_page_source`) just like op54.
    let (pdf, resolved_page_id) =
        crate::pdf_source::load_viewer_page_source(bytes.as_slice(), bytes.len() as u64, 1)
            .unwrap();

    // Default viewer search extraction.
    let raw = read_page_text(&pdf, resolved_page_id, &TextOptions::default()).unwrap();
    let json: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(joined_text(&json), "中文检索");
    assert_eq!(json["items"][0]["dir"], "ltr");
    assert!((json["items"][0]["width"].as_f64().unwrap() - 144.0).abs() < 1e-6);
    assert!((json["items"][0]["height"].as_f64().unwrap() - 36.0).abs() < 1e-6);
    assert_eq!(
        json["items"][0]["transform"],
        serde_json::json!([36.0, 0.0, 0.0, 36.0, 72.0, 700.0])
    );
    let fn_key = json["items"][0]["fontName"].as_str().unwrap();
    assert_eq!(json["styles"][fn_key]["vertical"], false);
    assert!((json["styles"][fn_key]["ascent"].as_f64().unwrap() - 0.88).abs() < 1e-6);
    assert!((json["styles"][fn_key]["descent"].as_f64().unwrap() + 0.12).abs() < 1e-6);

    // OCR existing-text probe options (MediaBox + ActualText + Annotations).
    let ocr_opts = TextOptions {
        text_box: TextBox::Media,
        apply_actual_text: true,
        include_annotation_text: true,
        ..TextOptions::default()
    };
    let ocr_raw = read_page_text(&pdf, resolved_page_id, &ocr_opts).unwrap();
    let ocr_json: Value = serde_json::from_slice(&ocr_raw).unwrap();
    assert_eq!(joined_text(&ocr_json), "中文检索");

    // Spatial CID-keyed /W widths, mixed Latin + CJK, Tw word spacing, and invisible 3 Tr OCR text.
    let mut mixed_spec = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FLatin 20 Tf 72 700 Td (Doc: ) Tj /FCjk 20 Tf 5 Tw <004100204E2D6587> Tj 3 Tr 0 -30 Td <68C07D22> Tj ET",
    );
    mixed_spec.w = Some(vec![1.into(), 95.into(), 500.into()]);
    let (mixed_bytes, mixed_page) = build_cjk_type0_single_page_pdf(mixed_spec);
    let mixed_json = open_and_read_json(&mixed_bytes, mixed_page, &ocr_opts);
    assert!(joined_text(&mixed_json).contains("Doc:"));
    assert!(joined_text(&mixed_json).contains("A 中文"));
    assert!(joined_text(&mixed_json).contains("检索"));
    // Verify spatial width of 'A' (CID 34 -> W=500 -> 10pt) + Tw=5 space (15pt) + '中文' (40pt)
    let items = mixed_json["items"].as_array().unwrap();
    let a_item = items.iter().find(|it| it["str"] == "A").unwrap();
    assert!((a_item["width"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    let cjk_item = items.iter().find(|it| it["str"] == "中文").unwrap();
    assert!((cjk_item["width"].as_f64().unwrap() - 40.0).abs() < 1e-6);
}

#[test]
fn cjk_broader_adobe_collections_vertical_astral_and_cidsysteminfo_without_tounicode() {
    // 1. Adobe-Japan1 variable-length Shift-JIS (90ms-RKSJ-H: 1-byte ASCII + 2-byte hiragana)
    let (jp_h_bytes, jp_h_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "HeiseiMin-W3",
        b"90ms-RKSJ-H",
        Some(("Adobe", "Japan1", 2)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <414282A082A2> Tj ET",
    ));
    let jp_h = open_and_read_json(&jp_h_bytes, jp_h_page, &TextOptions::default());
    assert_eq!(joined_text(&jp_h), "ABあい");
    assert!((jp_h["items"][0]["width"].as_f64().unwrap() - 80.0).abs() < 1e-6);

    // 2. Adobe-Japan1 vertical Shift-JIS (90ms-RKSJ-V with DW2)
    let mut jp_v_spec = CjkType0TestSpec::new(
        "HeiseiMin-W3",
        b"90ms-RKSJ-V",
        Some(("Adobe", "Japan1", 2)),
        b"BT /FCjk 20 Tf 1 0 0 1 200 700 Tm <82A082A2> Tj ET",
    );
    jp_v_spec.dw2 = Some(vec![880.into(), (-1200).into()]);
    let (jp_v_bytes, jp_v_page) = build_cjk_type0_single_page_pdf(jp_v_spec);
    let jp_v = open_and_read_json(&jp_v_bytes, jp_v_page, &TextOptions::default());
    assert_eq!(joined_text(&jp_v), "あい");
    assert_eq!(jp_v["items"][0]["dir"], "ttb");
    assert!((jp_v["items"][0]["height"].as_f64().unwrap() - 48.0).abs() < 1e-6);
    assert_eq!(
        jp_v["styles"][jp_v["items"][0]["fontName"].as_str().unwrap()]["vertical"],
        true
    );

    // 3. Adobe-GB1 GBK-EUC-H (1-byte ASCII + 2-byte GBK) & 4-byte astral UniGB-UTF16-H (U+20087)
    let (gbk_bytes, gbk_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "STSong-Light",
        b"GBK-EUC-H",
        Some(("Adobe", "GB1", 2)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <41D6D0CEC4> Tj ET",
    ));
    assert_eq!(
        joined_text(&open_and_read_json(
            &gbk_bytes,
            gbk_page,
            &TextOptions::default()
        )),
        "A中文"
    );

    let (gb_utf16_bytes, gb_utf16_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UTF16-H",
        Some(("Adobe", "GB1", 5)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <4E2DD840DC87> Tj ET",
    ));
    assert_eq!(
        joined_text(&open_and_read_json(
            &gb_utf16_bytes,
            gb_utf16_page,
            &TextOptions::default()
        )),
        "中\u{20087}"
    );

    // 4. Adobe-CNS1 ETen-B5-H (Big5)
    let (cns_bytes, cns_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "MSung-Light",
        b"ETen-B5-H",
        Some(("Adobe", "CNS1", 0)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <41A4A4A4E5> Tj ET",
    ));
    assert_eq!(
        joined_text(&open_and_read_json(
            &cns_bytes,
            cns_page,
            &TextOptions::default()
        )),
        "A中文"
    );

    // 5. Adobe-Korea1 KSCms-UHC-H (Unified Hangul Code)
    let (kr_bytes, kr_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "HYGoThic-Medium",
        b"KSCms-UHC-H",
        Some(("Adobe", "Korea1", 1)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <41C7D1B1DB> Tj ET",
    ));
    assert_eq!(
        joined_text(&open_and_read_json(
            &kr_bytes,
            kr_page,
            &TextOptions::default()
        )),
        "A한글"
    );

    // 6. Identity-H and Identity-V with Adobe CJK CIDSystemInfo and no /ToUnicode
    let mut id_h_spec = CjkType0TestSpec::new(
        "SimSun",
        b"Identity-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <0022032E> Tj ET",
    );
    id_h_spec.cid_subtype = "CIDFontType2";
    id_h_spec.w = Some(vec![34.into(), Object::Array(vec![500.into()])]);
    let (id_h_bytes, id_h_page) = build_cjk_type0_single_page_pdf(id_h_spec);
    let id_h = open_and_read_json(&id_h_bytes, id_h_page, &TextOptions::default());
    assert_eq!(joined_text(&id_h), "A!");
    assert!((id_h["items"][0]["width"].as_f64().unwrap() - 30.0).abs() < 1e-6);

    let mut id_v_spec = CjkType0TestSpec::new(
        "HeiseiMin-W3",
        b"Identity-V",
        Some(("Adobe", "Japan1", 6)),
        b"BT /FCjk 20 Tf 1 0 0 1 200 700 Tm <00220400> Tj ET",
    );
    id_v_spec.dw2 = Some(vec![880.into(), (-1000).into()]);
    let (id_v_bytes, id_v_page) = build_cjk_type0_single_page_pdf(id_v_spec);
    let id_v = open_and_read_json(&id_v_bytes, id_v_page, &TextOptions::default());
    assert_eq!(joined_text(&id_v), "AΞ");
    assert_eq!(id_v["items"][0]["dir"], "ttb");

    // 7. Explicit /ToUnicode overrides CIDSystemInfo on predefined CJK CMap while preserving /W by CID
    let override_tu = b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 2 beginbfchar <0041> <0059> <4E2D> <0058> endbfchar endcmap";
    let mut ov_spec = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <00414E2D> Tj ET",
    );
    ov_spec.w = Some(vec![34.into(), Object::Array(vec![500.into()])]);
    ov_spec.to_unicode = Some(override_tu);
    let (ov_bytes, ov_page) = build_cjk_type0_single_page_pdf(ov_spec);
    let ov_json = open_and_read_json(&ov_bytes, ov_page, &TextOptions::default());
    assert_eq!(joined_text(&ov_json), "YX");
    assert!((ov_json["items"][0]["width"].as_f64().unwrap() - 30.0).abs() < 1e-6);
}

#[test]
fn cjk_fail_closed_identity_without_tounicode_mismatches_notdef_and_bounds() {
    // 1. Identity-H with Adobe-Identity and no /ToUnicode MUST NEVER guess.
    let mut s1 = CjkType0TestSpec::new(
        "CustomFont",
        b"Identity-H",
        Some(("Adobe", "Identity", 0)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <00220023> Tj ET",
    );
    s1.cid_subtype = "CIDFontType2";
    let (id_adobe_id, p1) = build_cjk_type0_single_page_pdf(s1);
    assert_eq!(
        open_and_read(&id_adobe_id, p1, &TextOptions::default()),
        b"null"
    );

    // 2. Identity-H with missing CIDSystemInfo and no /ToUnicode MUST decline.
    let mut s2 = CjkType0TestSpec::new(
        "CustomFont",
        b"Identity-H",
        None,
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <00220023> Tj ET",
    );
    s2.cid_subtype = "CIDFontType2";
    let (id_missing_csi, p2) = build_cjk_type0_single_page_pdf(s2);
    assert_eq!(
        open_and_read(&id_missing_csi, p2, &TextOptions::default()),
        b"null"
    );

    // 3. Identity-H with non-Adobe Registry and no /ToUnicode MUST decline.
    let (id_custom_reg, p3) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "CustomFont",
        b"Identity-H",
        Some(("Vendor", "GB1", 0)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <0022> Tj ET",
    ));
    assert_eq!(
        open_and_read(&id_custom_reg, p3, &TextOptions::default()),
        b"null"
    );

    // 4. Identity-V with Adobe-Identity and no /ToUnicode MUST decline.
    let (id_v_adobe_id, p4) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "CustomVert",
        b"Identity-V",
        Some(("Adobe", "Identity", 0)),
        b"BT /FCjk 20 Tf 1 0 0 1 200 700 Tm <0022> Tj ET",
    ));
    assert_eq!(
        open_and_read(&id_v_adobe_id, p4, &TextOptions::default()),
        b"null"
    );

    // 5. Identity-H + CIDFontType2 + standard Latin BaseFont + Adobe-GB1 declines
    //    (guarding PDF.js's standard-font CIDFontType2 override).
    let mut s5 = CjkType0TestSpec::new(
        "ABCDEF+ArialMT",
        b"Identity-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <0022> Tj ET",
    );
    s5.cid_subtype = "CIDFontType2";
    let (id_latin_std, p5) = build_cjk_type0_single_page_pdf(s5);
    assert_eq!(
        open_and_read(&id_latin_std, p5, &TextOptions::default()),
        b"null"
    );

    // 6. Predefined CJK CMap without /ToUnicode and missing / Adobe-Identity / mismatched CIDSystemInfo MUST decline.
    for csi in [
        None,
        Some(("Adobe", "Identity", 0)),
        Some(("Adobe", "Japan1", 5)),
    ] {
        let (bytes, page_id) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
            "STSong-Light",
            b"UniGB-UCS2-H",
            csi,
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <4E2D> Tj ET",
        ));
        assert_eq!(
            open_and_read(&bytes, page_id, &TextOptions::default()),
            b"null"
        );
    }

    // 7. Unmapped/notdef control code (<0001> in UniGB-UCS2-H) MUST fail closed (never map to space).
    let (notdef_bytes, notdef_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <00014E2D> Tj ET",
    ));
    assert_eq!(
        open_and_read(&notdef_bytes, notdef_page, &TextOptions::default()),
        b"null"
    );

    // 8. Truncated / out-of-codespace sequences fail closed.
    for (enc, csi, stream) in [
        (
            b"UniGB-UCS2-H".as_slice(),
            ("Adobe", "GB1", 4),
            b"BT /FCjk 20 Tf <4E> Tj ET".as_slice(),
        ),
        (
            b"90ms-RKSJ-H",
            ("Adobe", "Japan1", 2),
            b"BT /FCjk 20 Tf <82> Tj ET",
        ),
        (
            b"UniGB-UTF16-H",
            ("Adobe", "GB1", 5),
            b"BT /FCjk 20 Tf <D840> Tj ET",
        ),
    ] {
        let (bytes, page_id) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
            "TestCJK",
            enc,
            Some(csi),
            stream,
        ));
        assert_eq!(
            open_and_read(&bytes, page_id, &TextOptions::default()),
            b"null"
        );
    }

    // 9. Public negative fixtures: Identity-H + Adobe-Identity + no /ToUnicode must remain b"null".
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    for rel in [
        "tests/fixtures/electron/interop/print-semitic/hebrew-reference.pdf",
        "tests/fixtures/electron/interop/print-semitic/hebrew-punctuation-reference.pdf",
        "tests/fixtures/electron/interop/print-semitic/syriac-punctuation-reference.pdf",
    ] {
        let path = repo_root.join(rel);
        let bytes = std::fs::read(&path).unwrap();
        let (pdf, page_id) =
            crate::pdf_source::load_viewer_page_source(bytes.as_slice(), bytes.len() as u64, 1)
                .unwrap();
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null",
            "expected Identity-H without ToUnicode to decline on {rel}"
        );
    }

    // 10. Glyph work budget is enforced on predefined CJK CMap decoding.
    let (budget_bytes, budget_page) = build_cjk_type0_single_page_pdf(CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "GB1", 4)),
        b"BT /FCjk 20 Tf 72 700 Td <4E2D658768C07D22> Tj ET",
    ));
    let pdf =
        SourcePdf::open_plaintext(budget_bytes.as_slice(), budget_bytes.len() as u64).unwrap();
    assert_eq!(
        read_page_text_with_limits(
            &pdf,
            budget_page,
            &TextOptions::default(),
            Limits {
                max_glyphs: 3,
                ..Limits::PRODUCTION
            },
        )
        .unwrap(),
        b"null"
    );
}

#[test]
fn cjk_four_byte_codes_with_explicit_tounicode_overrides_and_cid_metrics() {
    // 1. UniGB-UTF16-H with explicit /ToUnicode containing ONLY a 4-byte override
    //    (<D840DC87> -> 'X', CID 22048). Must NOT drop the 4-byte entry and silently
    //    fall back to Adobe-GB1-UCS2 (U+20087), and /W must remain keyed by CID.
    let only_4byte_tu = b"begincmap 2 begincodespacerange <0000> <FFFF> <D800DC00> <DBFFDFFF> endcodespacerange 1 beginbfchar <D840DC87> <0058> endbfchar endcmap";
    let mut s1 = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UTF16-H",
        Some(("Adobe", "GB1", 5)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
    );
    s1.w = Some(vec![22048.into(), Object::Array(vec![600.into()])]);
    s1.to_unicode = Some(only_4byte_tu);
    let (b1, p1) = build_cjk_type0_single_page_pdf(s1);
    let j1 = open_and_read_json(&b1, p1, &TextOptions::default());
    assert_eq!(joined_text(&j1), "X");
    assert!((j1["items"][0]["width"].as_f64().unwrap() - 12.0).abs() < 1e-6);

    // 2. UniGB-UTF16-H with mixed 2-byte (<4E2D>, CID 4559) + 4-byte (<D840DC87>, CID 22048)
    //    using bfrange over 4-byte codes, later bfchar precedence, and distinct CID widths.
    let mixed_gb_tu = b"begincmap
2 begincodespacerange <0000> <FFFF> <D800DC00> <DBFFDFFF> endcodespacerange
1 beginbfrange <D840DC85> <D840DC88> <0041> endbfrange
1 beginbfchar <4E2D> <005A> endbfchar
endcmap";
    let mut s2 = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UTF16-H",
        Some(("Adobe", "GB1", 5)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <4E2DD840DC87> Tj ET",
    );
    s2.w = Some(vec![
        4559.into(),
        Object::Array(vec![700.into()]),
        22048.into(),
        Object::Array(vec![600.into()]),
    ]);
    s2.to_unicode = Some(mixed_gb_tu);
    let (b2, p2) = build_cjk_type0_single_page_pdf(s2);
    let j2 = open_and_read_json(&b2, p2, &TextOptions::default());
    assert_eq!(joined_text(&j2), "ZC");
    assert!((j2["items"][0]["width"].as_f64().unwrap() - 26.0).abs() < 1e-6);

    // 3. UniJIS-UTF16-H with 2-byte (<0041>, CID 34) + 4-byte (<D840DC0B>, CID 13839)
    //    mapped to a multi-codepoint ligature ("RS") via /ToUnicode + CID-keyed /W.
    let jis_h_tu = b"begincmap
2 begincodespacerange <0000> <FFFF> <D800DC00> <DBFFDFFF> endcodespacerange
2 beginbfchar
<0041> <0051>
<D840DC0B> <00520053>
endbfchar
endcmap";
    let mut s3 = CjkType0TestSpec::new(
        "HeiseiMin-W3",
        b"UniJIS-UTF16-H",
        Some(("Adobe", "Japan1", 6)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <0041D840DC0B> Tj ET",
    );
    s3.w = Some(vec![
        34.into(),
        Object::Array(vec![500.into()]),
        13839.into(),
        Object::Array(vec![800.into()]),
    ]);
    s3.to_unicode = Some(jis_h_tu);
    let (b3, p3) = build_cjk_type0_single_page_pdf(s3);
    let j3 = open_and_read_json(&b3, p3, &TextOptions::default());
    assert_eq!(joined_text(&j3), "QRS");
    assert!((j3["items"][0]["width"].as_f64().unwrap() - 26.0).abs() < 1e-6);

    // 4. UniJIS-UTF16-V (vertical) with 4-byte <D840DC0B> (CID 13839) overridden via
    //    bfrange array to an astral scalar (U+1F600) and CID-keyed /W2 vertical metrics.
    let jis_v_tu = b"begincmap
2 begincodespacerange <0000> <FFFF> <D800DC00> <DBFFDFFF> endcodespacerange
1 beginbfrange <D840DC0A> <D840DC0C> [<0041> <D83DDE00> <0043>] endbfrange
endcmap";
    let mut s4 = CjkType0TestSpec::new(
        "HeiseiMin-W3",
        b"UniJIS-UTF16-V",
        Some(("Adobe", "Japan1", 6)),
        b"BT /FCjk 20 Tf 1 0 0 1 200 700 Tm <D840DC0B> Tj ET",
    );
    s4.dw2 = Some(vec![880.into(), (-1000).into()]);
    s4.w2 = Some(vec![
        13839.into(),
        Object::Array(vec![(-1400).into(), 500.into(), 880.into()]),
    ]);
    s4.to_unicode = Some(jis_v_tu);
    let (b4, p4) = build_cjk_type0_single_page_pdf(s4);
    let j4 = open_and_read_json(&b4, p4, &TextOptions::default());
    assert_eq!(joined_text(&j4), "\u{1F600}");
    assert_eq!(j4["items"][0]["dir"], "ttb");
    assert!((j4["items"][0]["height"].as_f64().unwrap() - 28.0).abs() < 1e-6);

    // 5. CNS-EUC-H mixed 1-byte (<41>, CID 13681) + 4-byte (<8EA2A1A1>, CID 5996)
    //    with explicit /ToUnicode and CID-keyed /W.
    let cns_tu = b"begincmap
2 begincodespacerange <00> <7F> <8EA1A1A1> <8EAFA1FE> endcodespacerange
2 beginbfchar <41> <004B> <8EA2A1A1> <004C> endbfchar
endcmap";
    let mut s5 = CjkType0TestSpec::new(
        "MSung-Light",
        b"CNS-EUC-H",
        Some(("Adobe", "CNS1", 4)),
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <418EA2A1A1> Tj ET",
    );
    s5.w = Some(vec![
        13681.into(),
        Object::Array(vec![500.into()]),
        5996.into(),
        Object::Array(vec![750.into()]),
    ]);
    s5.to_unicode = Some(cns_tu);
    let (b5, p5) = build_cjk_type0_single_page_pdf(s5);
    let j5 = open_and_read_json(&b5, p5, &TextOptions::default());
    assert_eq!(joined_text(&j5), "KL");
    assert!((j5["items"][0]["width"].as_f64().unwrap() - 25.0).abs() < 1e-6);

    // 6. Explicit 4-byte /ToUnicode succeeds without /CIDSystemInfo.
    let mut s6 = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UTF16-H",
        None,
        b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
    );
    s6.to_unicode = Some(only_4byte_tu);
    let (b6, p6) = build_cjk_type0_single_page_pdf(s6);
    let j6 = open_and_read_json(&b6, p6, &TextOptions::default());
    assert_eq!(joined_text(&j6), "X");

    // 7. Fail-closed negatives:
    //    - Partial /ToUnicode omitting a drawn 4-byte code declines (never falls back to CIDSystemInfo or raw code).
    //    - /ToUnicode with empty <> or lone surrogate override on 4-byte code declines.
    //    - /ToUnicode with /Identity-H usecmap declines on unmapped 4-byte code (never assumes code == Unicode).
    //    - No /ToUnicode without valid CIDSystemInfo still declines.
    let partial_tu = b"begincmap 1 beginbfchar <4E2D> <0059> endbfchar endcmap";
    let empty_4byte_tu = b"begincmap 1 beginbfchar <D840DC87> <> endbfchar endcmap";
    let surrogate_4byte_tu = b"begincmap 1 beginbfchar <D840DC87> <D800> endbfchar endcmap";
    let identity_usecmap_tu = b"begincmap /Identity-H usecmap endcmap";
    for (tu, csi, content) in [
        (
            Some(partial_tu.as_slice()),
            Some(("Adobe", "GB1", 5)),
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <4E2DD840DC87> Tj ET".as_slice(),
        ),
        (
            Some(empty_4byte_tu.as_slice()),
            Some(("Adobe", "GB1", 5)),
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
        ),
        (
            Some(surrogate_4byte_tu.as_slice()),
            Some(("Adobe", "GB1", 5)),
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
        ),
        (
            Some(identity_usecmap_tu.as_slice()),
            Some(("Adobe", "GB1", 5)),
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
        ),
        (
            None,
            Some(("Adobe", "Identity", 0)),
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
        ),
        (
            None,
            None,
            b"BT /FCjk 20 Tf 1 0 0 1 72 700 Tm <D840DC87> Tj ET",
        ),
    ] {
        let mut neg = CjkType0TestSpec::new("STSong-Light", b"UniGB-UTF16-H", csi, content);
        neg.to_unicode = tu;
        let (nb, np) = build_cjk_type0_single_page_pdf(neg);
        assert_eq!(open_and_read(&nb, np, &TextOptions::default()), b"null");
    }
}

#[test]
fn tounicode_cmap_supports_wide_u32_codes_precedence_overflow_and_bounds() {
    // 1. Wide 3-byte and 4-byte keys across bfchar, cidchar, bfrange (UTF-16, integer, array),
    //    cidrange, u32::MAX boundary, and strict later-rule precedence (including invalid shadowing).
    let cmap_bytes = b"begincmap
2 begincodespacerange <0000> <FFFF> <D800DC00> <FFFFFFFF> endcodespacerange
1 beginbfrange <D840DC00> <D840DC10> <0041> endbfrange
1 beginbfrange <D840DC04> <D840DC06> <D83DDE00> endbfrange
1 beginbfchar
<D840DC05> <0058>
<D840DC06> <>
<D840DC07> <D800>
<8FA1A1> <0059>
endbfchar
1 begincidchar <D840DC20> 90 endcidchar
1 begincidrange <D840DC30> <D840DC32> 97 endcidrange
2 beginbfrange
<D840DC40> <D840DC42> 48
<FFFFFFFE> <FFFFFFFF> [<004D> 78]
endbfrange
endcmap";
    let parsed = cmap::parse_to_unicode_cmap(cmap_bytes, 4).unwrap();
    // Left remnant of initial range
    assert_eq!(parsed.lookup(0xD840_DC00).as_deref(), Some("A"));
    assert_eq!(parsed.lookup(0xD840_DC03).as_deref(), Some("D"));
    // Middle overlapping astral UTF-16 range, then later bfchar override & invalid shadows
    assert_eq!(parsed.lookup(0xD840_DC04).as_deref(), Some("\u{1F600}"));
    assert_eq!(parsed.lookup(0xD840_DC05).as_deref(), Some("X"));
    assert_eq!(parsed.lookup(0xD840_DC06), None);
    assert_eq!(parsed.lookup(0xD840_DC07), None);
    // Shifted right remnant of initial range (0xD840DC08 is offset 8 -> 'I')
    assert_eq!(parsed.lookup(0xD840_DC08).as_deref(), Some("I"));
    assert_eq!(parsed.lookup(0xD840_DC10).as_deref(), Some("Q"));
    // 3-byte bfchar, 4-byte cidchar, cidrange, integer bfrange, and u32::MAX array bfrange
    assert_eq!(parsed.lookup(0x008F_A1A1).as_deref(), Some("Y"));
    assert_eq!(parsed.lookup(0xD840_DC20).as_deref(), Some("Z"));
    assert_eq!(parsed.lookup(0xD840_DC30).as_deref(), Some("a"));
    assert_eq!(parsed.lookup(0xD840_DC32).as_deref(), Some("c"));
    assert_eq!(parsed.lookup(0xD840_DC40).as_deref(), Some("0"));
    assert_eq!(parsed.lookup(0xD840_DC42).as_deref(), Some("2"));
    assert_eq!(parsed.lookup(0xFFFF_FFFE).as_deref(), Some("M"));
    assert_eq!(parsed.lookup(0xFFFF_FFFF).as_deref(), Some("N"));

    // 2. Full 32-bit range <00000000> <FFFFFFFF> <0041> stays O(1) memory, decodes valid
    //    UTF-16 prefix, and fails closed on overflowing tail.
    let huge_utf16 = cmap::parse_to_unicode_cmap(
        b"begincmap 1 beginbfrange <00000000> <FFFFFFFF> <0041> endbfrange endcmap",
        4,
    )
    .unwrap();
    assert_eq!(huge_utf16.lookup(0x0000_0000).as_deref(), Some("A"));
    assert_eq!(huge_utf16.lookup(0x0000_FFBE).as_deref(), Some("\u{FFFF}"));
    assert_eq!(huge_utf16.lookup(0x0000_FFBF), None);
    assert_eq!(huge_utf16.lookup(0xD840_DC87), None);
    assert_eq!(huge_utf16.lookup(0xFFFF_FFFF), None);

    // 3. Full 32-bit codepoint range fails closed above char::MAX and on surrogates,
    //    and right-remnant shifting past char::MAX marks the remnant invalid.
    let huge_cp = cmap::parse_to_unicode_cmap(
        b"begincmap
1 begincidrange <00000000> <FFFFFFFF> 65 endcidrange
1 begincidrange <00000000> <00200000> 97 endcidrange
endcmap",
        4,
    )
    .unwrap();
    assert_eq!(huge_cp.lookup(0x0000_0000).as_deref(), Some("a"));
    assert_eq!(huge_cp.lookup(0x0000_D800 - 97), None);
    assert_eq!(huge_cp.lookup(0x0020_0001), None);
    assert_eq!(huge_cp.lookup(0xFFFF_FFFF), None);

    // 4. usecmap /Identity-H keeps 16-bit BMP identity and honors explicit 4-byte overrides,
    //    but NEVER maps unmapped 3- or 4-byte codes (even valid Unicode scalars like 0x00010041).
    let id_override = cmap::parse_to_unicode_cmap(
        b"begincmap /Identity-H usecmap 1 beginbfchar <D840DC87> <0058> endbfchar endcmap",
        4,
    )
    .unwrap();
    assert_eq!(id_override.lookup(0x0041).as_deref(), Some("A"));
    assert_eq!(id_override.lookup(0xD840_DC87).as_deref(), Some("X"));
    assert_eq!(id_override.lookup(0x0001_0041), None);
    assert_eq!(id_override.lookup(0xD840_DC88), None);

    // 5. Reversed 4-byte range is a no-op; range/entry budgets still apply to 4-byte rules.
    let reversed = cmap::parse_to_unicode_cmap(
        b"begincmap 1 beginbfrange <D840DC88> <D840DC85> <0041> endbfrange endcmap",
        4,
    )
    .unwrap();
    assert!(reversed.is_empty());

    let mut over_budget = b"begincmap 5 beginbfrange\n".to_vec();
    for i in 0u8..5 {
        over_budget.extend_from_slice(
            format!("<D840DC{:02X}> <D840DC{:02X}> <0041>\n", i * 4, i * 4 + 2).as_bytes(),
        );
    }
    over_budget.extend_from_slice(b"endbfrange endcmap");
    assert_eq!(
        cmap::parse_to_unicode_cmap_with_limits(&over_budget, 4, 4096, 1000, 100, 4).unwrap_err(),
        Decline::BudgetExceeded
    );
}

struct Type3TestSpec<'a> {
    font_matrix: Option<Vec<Object>>,
    font_bbox: Option<Vec<Object>>,
    first_char: Option<i64>,
    last_char: Option<i64>,
    widths: Option<Vec<Object>>,
    encoding: Option<Object>,
    to_unicode: Option<&'a [u8]>,
    descriptor: Option<Dictionary>,
    char_procs: Option<Object>,
    content: &'a [u8],
    crop_box: Option<[i64; 4]>,
}

impl<'a> Type3TestSpec<'a> {
    fn with_to_unicode(content: &'a [u8], to_unicode: &'a [u8]) -> Self {
        Self {
            font_matrix: Some(vec![
                0.001_f32.into(),
                0.into(),
                0.into(),
                0.001_f32.into(),
                0.into(),
                0.into(),
            ]),
            font_bbox: Some(vec![0.into(), 0.into(), 600.into(), 700.into()]),
            first_char: Some(1),
            last_char: Some(2),
            widths: Some(vec![600.into(), 500.into()]),
            encoding: Some(Object::Dictionary(dictionary! {
                "Type" => "Encoding",
                "Differences" => vec![1.into(), Object::Name(b"g1".to_vec()), Object::Name(b"g2".to_vec())],
            })),
            to_unicode: Some(to_unicode),
            descriptor: None,
            char_procs: None,
            content,
            crop_box: None,
        }
    }
}

fn build_type3_single_page_pdf(spec: Type3TestSpec<'_>) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let char_proc_stream = doc.add_object(Stream::new(
        dictionary! {},
        // Deliberately embed bogus text operators inside CharProc to prove
        // Type3 text extraction never reads or executes CharProcs.
        b"600 0 0 0 600 700 d1 BT /F1 12 Tf (POISON_CHARPROC) Tj ET".to_vec(),
    ));
    let char_procs_obj = spec.char_procs.unwrap_or_else(|| {
        doc.add_object(dictionary! {
            "g1" => char_proc_stream,
            "g2" => char_proc_stream,
        })
        .into()
    });
    let mut font_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "CharProcs" => char_procs_obj,
    };
    if let Some(matrix) = spec.font_matrix {
        font_dict.set("FontMatrix", Object::Array(matrix));
    }
    if let Some(bbox) = spec.font_bbox {
        font_dict.set("FontBBox", Object::Array(bbox));
    }
    if let Some(first) = spec.first_char {
        font_dict.set("FirstChar", first);
    }
    if let Some(last) = spec.last_char {
        font_dict.set("LastChar", last);
    }
    if let Some(widths) = spec.widths {
        font_dict.set("Widths", Object::Array(widths));
    }
    if let Some(encoding) = spec.encoding {
        let enc_ref = match encoding {
            Object::Dictionary(d) => doc.add_object(d).into(),
            other => other,
        };
        font_dict.set("Encoding", enc_ref);
    }
    if let Some(cmap) = spec.to_unicode {
        let cmap_id = doc.add_object(Stream::new(dictionary! {}, cmap.to_vec()));
        font_dict.set("ToUnicode", cmap_id);
    }
    if let Some(desc) = spec.descriptor {
        let desc_id = doc.add_object(desc);
        font_dict.set("FontDescriptor", desc_id);
    }
    let font_id = doc.add_object(font_dict);
    let content_id = doc.add_object(Stream::new(dictionary! {}, spec.content.to_vec()));
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content_id,
    };
    if let Some([x0, y0, x1, y1]) = spec.crop_box {
        page_dict.set("CropBox", vec![x0.into(), y0.into(), x1.into(), y1.into()]);
    }
    doc.objects.insert(page_id, Object::Dictionary(page_dict));
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    (bytes, page_id)
}

const TYPE3_BASIC_TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
4 beginbfchar
<01> <0048>
<02> <0069>
<03> <0020>
<20> <0020>
endbfchar
endcmap
end
end";

fn assert_approx(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "{label}: actual={actual}, expected={expected}"
    );
}

#[test]
fn type3_extracts_public_compound_paint_fixture_via_op54_matching_pdfjs() {
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let pdf_bytes = std::fs::read(repo_root.join("tests/fixtures/viewer/compound-paint.pdf"))
        .expect("read compound-paint.pdf");
    let query = br#"{"kind":"text","pageNumber":5,"options":{}}"#;
    let op54_raw =
        crate::pdf_source::read_viewer_data(pdf_bytes.as_slice(), pdf_bytes.len() as u64, query)
            .unwrap();
    let env: serde_json::Value = serde_json::from_slice(&op54_raw).unwrap();
    assert_eq!(env["kind"], "text");
    let items = env["content"]["items"].as_array().unwrap();
    let non_empty: Vec<&serde_json::Value> = items
        .iter()
        .filter(|it| !it["str"].as_str().unwrap_or("").is_empty())
        .collect();
    assert_eq!(non_empty.len(), 4);
    assert_eq!(non_empty[0]["str"], "Helvetica Standard14 Type1");
    assert_eq!(non_empty[1]["str"], "Times-Bold Stroked Tr=1");
    assert_eq!(non_empty[2]["str"], "AAA");
    assert_eq!(non_empty[3]["str"], "CLIP");
    // Exact PDF.js parity for Type3 `AAA`: 3 * 600 * 0.001 * 72 = 129.6, height = 72.
    assert_approx(non_empty[2]["width"].as_f64().unwrap(), 129.6, "AAA width");
    assert_approx(non_empty[2]["height"].as_f64().unwrap(), 72.0, "AAA height");
    assert_eq!(
        non_empty[2]["transform"],
        serde_json::json!([72.0, 0.0, 0.0, 72.0, 40.0, 480.0])
    );
    let t3_font = non_empty[2]["fontName"].as_str().unwrap();
    assert_eq!(env["content"]["styles"][t3_font]["vertical"], false);
}

#[test]
fn type3_tounicode_fontmatrix_spacing_transforms_bounds_and_op54_never_reads_charprocs() {
    // 1. Standard FontMatrix [0.001 0 0 0.001 0 0] + [0 0 0 0] FontBBox + ToUnicode
    //    (also proves poisoned /CharProcs stream is never read or executed).
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_bbox = Some(vec![0.into(), 0.into(), 0.into(), 0.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let items = json["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["str"], "Hi");
        assert_approx(items[0]["width"].as_f64().unwrap(), 13.2, "std width");
        assert_approx(items[0]["height"].as_f64().unwrap(), 12.0, "std height");
        assert_eq!(
            items[0]["transform"],
            serde_json::json!([12.0, 0.0, 0.0, 12.0, 72.0, 700.0])
        );
    }

    // 2. Non-standard FontMatrix [0.002 0 0 0.002 0 0] at 12 Tf and 0.5 Tf.
    for (content, expected_w, expected_h, expected_tm) in [
        (
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET".as_slice(),
            13.2,
            12.0,
            serde_json::json!([12.0, 0.0, 0.0, 12.0, 72.0, 700.0]),
        ),
        (
            b"BT /F1 0.5 Tf 72 700 Td <0102> Tj ET".as_slice(),
            0.55,
            0.5,
            serde_json::json!([0.5, 0.0, 0.0, 0.5, 72.0, 700.0]),
        ),
    ] {
        let mut spec = Type3TestSpec::with_to_unicode(content, TYPE3_BASIC_TO_UNICODE);
        spec.font_matrix = Some(vec![
            0.002_f32.into(),
            0.into(),
            0.into(),
            0.002_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-100).into(), 300.into(), 400.into()]);
        spec.widths = Some(vec![300.into(), 250.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let item = &json["items"][0];
        assert_eq!(item["str"], "Hi");
        assert_approx(item["width"].as_f64().unwrap(), expected_w, "002 width");
        assert_approx(item["height"].as_f64().unwrap(), expected_h, "002 height");
        assert_eq!(item["transform"], expected_tm);
    }

    // 3. Unit FontMatrix [1 0 0 1 0 0] at 1 Tf and dvips-style [0.01 0 0 0.01 0 0] + TJ offset.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 1 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            1.into(),
            0.into(),
            0.into(),
            1.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-2).into(), 10.into(), 8.into()]);
        spec.widths = Some(vec![6.into(), 5.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let item = &json["items"][0];
        assert_eq!(item["str"], "Hi");
        assert_approx(item["width"].as_f64().unwrap(), 11.0, "unit width");
        assert_approx(item["height"].as_f64().unwrap(), 10.0, "unit height");
        assert_eq!(
            item["transform"],
            serde_json::json!([1.0, 0.0, 0.0, 10.0, 72.0, 700.0])
        );
    }
    {
        // TJ offset `-500` stays in thousandths of text space (`+0.5`), while widths use 0.01 * 1.
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 1 Tf 72 700 Td [<01> -500 <02>] TJ ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            0.01_f32.into(),
            0.into(),
            0.into(),
            0.01_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-200).into(), 600.into(), 800.into()]);
        spec.widths = Some(vec![60.into(), 50.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let item = &json["items"][0];
        assert_eq!(item["str"], "H i");
        assert_approx(item["width"].as_f64().unwrap(), 1.6, "dvips TJ width");
        assert_approx(item["height"].as_f64().unwrap(), 10.0, "dvips TJ height");
        assert_eq!(
            item["transform"],
            serde_json::json!([1.0, 0.0, 0.0, 10.0, 72.0, 700.0])
        );
    }

    // 4. Anisotropic positive diagonal FontMatrix [0.002 0 0 0.004 0 0] at 1 Tf.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 1 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            0.002_f32.into(),
            0.into(),
            0.into(),
            0.004_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-100).into(), 300.into(), 400.into()]);
        spec.widths = Some(vec![300.into(), 250.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let item = &json["items"][0];
        assert_eq!(item["str"], "Hi");
        assert_approx(item["width"].as_f64().unwrap(), 1.1, "aniso width");
        assert_approx(item["height"].as_f64().unwrap(), 2.0, "aniso height");
        assert_eq!(
            item["transform"],
            serde_json::json!([1.0, 0.0, 0.0, 2.0, 72.0, 700.0])
        );
    }

    // 5. Tc, Tw (only on byte 0x20, NOT on byte 0x03 mapped to U+0020), Tz, TJ, and Tm scaling.
    {
        let mut widths = vec![Object::Integer(0); 32];
        widths[0] = 300.into();
        widths[1] = 250.into();
        widths[31] = 150.into();
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 10 Tf 1 Tc 2 Tw 120 Tz 2 0 0 2 50 600 Tm [<0102> -100 <2001> 50 <02>] TJ ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            0.002_f32.into(),
            0.into(),
            0.into(),
            0.002_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-200).into(), 600.into(), 800.into()]);
        spec.first_char = Some(1);
        spec.last_char = Some(32);
        spec.widths = Some(widths);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let items = json["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["str"], "H i");
        assert_approx(
            items[0]["width"].as_f64().unwrap(),
            28.8,
            "Tc/Tw/Tz item0 w",
        );
        assert_approx(
            items[0]["height"].as_f64().unwrap(),
            20.0,
            "Tc/Tw/Tz item0 h",
        );
        assert_eq!(
            items[0]["transform"],
            serde_json::json!([24.0, 0.0, 0.0, 20.0, 50.0, 600.0])
        );
        assert_eq!(items[1]["str"], " ");
        assert_approx(items[1]["width"].as_f64().unwrap(), 9.6, "Tc/Tw/Tz ws w");
        assert_eq!(items[2]["str"], "Hi");
        assert_approx(
            items[2]["width"].as_f64().unwrap(),
            27.6,
            "Tc/Tw/Tz item2 w",
        );
        assert_approx(items[2]["transform"][4].as_f64().unwrap(), 98.0, "item2 x");
    }
    {
        let mut widths = vec![Object::Integer(0); 32];
        widths[0] = 600.into();
        widths[1] = 500.into();
        widths[2] = 250.into();
        widths[31] = 250.into();
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 5 Tw 72 700 Td <0103022001> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.first_char = Some(1);
        spec.last_char = Some(32);
        spec.widths = Some(widths);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let items = json["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["str"], "H i");
        assert_approx(
            items[0]["width"].as_f64().unwrap(),
            16.2,
            "non-0x20 space no Tw",
        );
        assert_eq!(items[1]["str"], " ");
        assert_approx(
            items[1]["width"].as_f64().unwrap(),
            8.0,
            "0x20 space gets Tw",
        );
        assert_eq!(items[2]["str"], "H");
        assert_approx(items[2]["width"].as_f64().unwrap(), 7.2, "trailing H width");
    }

    // 6. Rotated Tm + /ActualText + FontDescriptor (Ascent/Descent/Flags/MissingWidth) + CropBox.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 1 Tf 0 1 -1 0 200 300 Tm /Span << /ActualText (Custom) >> BDC <0102> Tj EMC ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            0.01_f32.into(),
            0.into(),
            0.into(),
            0.01_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), (-200).into(), 600.into(), 800.into()]);
        spec.widths = Some(vec![60.into(), 50.into()]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let opts = TextOptions {
            apply_actual_text: true,
            ..TextOptions::default()
        };
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &opts)).unwrap();
        let item = &json["items"][0];
        assert_eq!(item["str"], "Custom");
        assert_eq!(item["actualText"], true);
        assert_approx(item["width"].as_f64().unwrap(), 1.1, "rot ActualText w");
        assert_approx(item["height"].as_f64().unwrap(), 10.0, "rot ActualText h");
        assert_eq!(
            item["transform"],
            serde_json::json!([0.0, 1.0, -10.0, 0.0, 200.0, 300.0])
        );
    }
    {
        // Code 2 is outside FirstChar..=LastChar (1..=1), so uses FontDescriptor /MissingWidth = 400.
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj 0 -650 Td <01> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.first_char = Some(1);
        spec.last_char = Some(1);
        spec.widths = Some(vec![600.into()]);
        spec.descriptor = Some(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "MyType3",
            "Flags" => 34,
            "Ascent" => 750,
            "Descent" => -250,
            "MissingWidth" => 400,
        });
        spec.crop_box = Some([0, 100, 600, 800]);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let view_json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        let view_items = view_json["items"].as_array().unwrap();
        assert_eq!(view_items.len(), 1);
        assert_eq!(view_items[0]["str"], "Hi");
        assert_approx(
            view_items[0]["width"].as_f64().unwrap(),
            12.0,
            "MissingWidth",
        );
        let fname = view_items[0]["fontName"].as_str().unwrap();
        assert_eq!(view_json["styles"][fname]["fontFamily"], "serif");
        assert_approx(
            view_json["styles"][fname]["ascent"].as_f64().unwrap(),
            0.75,
            "descriptor ascent",
        );
        assert_approx(
            view_json["styles"][fname]["descent"].as_f64().unwrap(),
            -0.25,
            "descriptor descent",
        );
        let media_opts = TextOptions {
            text_box: TextBox::Media,
            ..TextOptions::default()
        };
        let media_json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &media_opts)).unwrap();
        let media_strs: Vec<&str> = media_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|it| it["str"].as_str())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(media_strs, vec!["Hi", "H"]);
    }

    // 7. Explicit WinAnsiEncoding and standard AGL /Differences without /ToUnicode,
    //    plus range-backed op54 with an unreadable/corrupt Flate CharProc stream.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td (AB) Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.encoding = Some(Object::Name(b"WinAnsiEncoding".to_vec()));
        spec.first_char = Some(65);
        spec.last_char = Some(66);
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        assert_eq!(json["items"][0]["str"], "AB");
        assert_approx(
            json["items"][0]["width"].as_f64().unwrap(),
            13.2,
            "WinAnsi w",
        );
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![
                1.into(),
                Object::Name(b"alpha".to_vec()),
                Object::Name(b"beta".to_vec()),
            ],
        }));
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let json: serde_json::Value =
            serde_json::from_slice(&open_and_read(&bytes, page_id, &TextOptions::default()))
                .unwrap();
        assert_eq!(json["items"][0]["str"], "αβ");
        assert_approx(
            json["items"][0]["width"].as_f64().unwrap(),
            13.2,
            "AGL diff w",
        );
    }
    {
        // Corrupt Flate CharProc stream via range-backed op54 must succeed because
        // CharProcs streams are never fetched or decoded.
        let mut doc = Document::with_version("1.7");
        let corrupt_charproc = doc.add_object(Stream::new(
            dictionary! { "Filter" => "FlateDecode" },
            b"not-valid-zlib-bytes-at-all".to_vec(),
        ));
        let char_procs_id = doc.add_object(dictionary! {
            "g1" => corrupt_charproc,
            "g2" => corrupt_charproc,
        });
        let enc_id = doc.add_object(dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![1.into(), Object::Name(b"g1".to_vec()), Object::Name(b"g2".to_vec())],
        });
        let cmap_id = doc.add_object(Stream::new(dictionary! {}, TYPE3_BASIC_TO_UNICODE.to_vec()));
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type3",
            "FontMatrix" => vec![0.001_f32.into(), 0.into(), 0.into(), 0.001_f32.into(), 0.into(), 0.into()],
            "FontBBox" => vec![0.into(), 0.into(), 600.into(), 700.into()],
            "CharProcs" => char_procs_id,
            "Encoding" => enc_id,
            "FirstChar" => 1,
            "LastChar" => 2,
            "Widths" => vec![600.into(), 500.into()],
            "ToUnicode" => cmap_id,
        });
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET".to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let op54 = crate::pdf_source::read_viewer_data(
            bytes.as_slice(),
            bytes.len() as u64,
            br#"{"kind":"text","pageNumber":1,"options":{}}"#,
        )
        .unwrap();
        let env: serde_json::Value = serde_json::from_slice(&op54).unwrap();
        assert_eq!(env["kind"], "text");
        assert_eq!(env["content"]["items"][0]["str"], "Hi");
    }
}

#[test]
fn type3_declines_malformed_nonstandard_unmapped_and_overbudget_cases() {
    let assert_declines = |spec: Type3TestSpec<'_>, expected: Decline, label: &str| {
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
            Err(expected),
            "{label}"
        );
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null",
            "{label} public null"
        );
    };

    // 1. Bare invalid Type3 dictionary (same shape as TS `invalid-type3.pdf`).
    {
        let mut doc = Document::with_version("1.7");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type3",
            "BaseFont" => "Helvetica",
        });
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 720 Td (unreadable) Tj ET".to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(&pdf, page_id, &TextOptions::default(), Limits::PRODUCTION),
            Err(Decline::UnsupportedFont)
        );
        assert_eq!(
            read_page_text(&pdf, page_id, &TextOptions::default()).unwrap(),
            b"null"
        );
    }

    // 2. Non-dictionary /CharProcs.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.char_procs = Some(Object::Null);
        assert_declines(spec, Decline::UnsupportedFont, "null CharProcs");
    }

    // 3. Rotated, sheared, translated, singular, and negative /FontMatrix.
    for (label, matrix) in [
        (
            "rotated FontMatrix",
            vec![
                0.into(),
                0.001_f32.into(),
                (-0.001_f32).into(),
                0.into(),
                0.into(),
                0.into(),
            ],
        ),
        (
            "sheared FontMatrix",
            vec![
                0.001_f32.into(),
                0.0005_f32.into(),
                0.into(),
                0.001_f32.into(),
                0.into(),
                0.into(),
            ],
        ),
        (
            "translated FontMatrix",
            vec![
                0.001_f32.into(),
                0.into(),
                0.into(),
                0.001_f32.into(),
                10.into(),
                0.into(),
            ],
        ),
        (
            "zero-scale FontMatrix",
            vec![
                0.into(),
                0.into(),
                0.into(),
                0.001_f32.into(),
                0.into(),
                0.into(),
            ],
        ),
        (
            "negative-scale FontMatrix",
            vec![
                (-0.001_f32).into(),
                0.into(),
                0.into(),
                0.001_f32.into(),
                0.into(),
                0.into(),
            ],
        ),
    ] {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(matrix);
        assert_declines(spec, Decline::UnsupportedFontMetrics, label);
    }

    // 4. Non-standard /FontMatrix with empty [0 0 0 0] /FontBBox declines rather than
    //    reading /CharProcs to guess height.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_matrix = Some(vec![
            0.002_f32.into(),
            0.into(),
            0.into(),
            0.002_f32.into(),
            0.into(),
            0.into(),
        ]);
        spec.font_bbox = Some(vec![0.into(), 0.into(), 0.into(), 0.into()]);
        assert_declines(
            spec,
            Decline::UnsupportedFontMetrics,
            "non-standard FontMatrix with empty FontBBox",
        );
    }

    // 5. Missing /FontBBox, missing /Widths, mismatched /Widths length, reversed FirstChar/LastChar.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.font_bbox = None;
        assert_declines(spec, Decline::UnsupportedFontMetrics, "missing FontBBox");
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.widths = None;
        assert_declines(spec, Decline::UnsupportedFontMetrics, "missing Widths");
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.widths = Some(vec![600.into()]);
        assert_declines(
            spec,
            Decline::UnsupportedFontMetrics,
            "Widths length mismatch",
        );
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.first_char = Some(5);
        spec.last_char = Some(2);
        assert_declines(
            spec,
            Decline::UnsupportedFontMetrics,
            "FirstChar > LastChar",
        );
    }

    // 6. Missing /Encoding or empty /Encoding without /ToUnicode.
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.encoding = None;
        assert_declines(spec, Decline::UnsupportedEncoding, "missing Encoding");
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.encoding = Some(Object::Dictionary(dictionary! { "Type" => "Encoding" }));
        assert_declines(
            spec,
            Decline::UnsupportedEncoding,
            "empty Encoding dict without ToUnicode",
        );
    }

    // 7. No encoding guesses:
    //    - custom glyph names without /ToUnicode
    //    - omitted /BaseEncoding does NOT fall back to StandardEncoding
    //    - identity-difference names (/G41, /C65) are NOT guessed on Type3
    //    - `.notdef` in /Differences masks BaseEncoding and declines if drawn
    //    - partial /ToUnicode missing a rendered code declines (even with WinAnsi or /Differences)
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <0102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        assert_declines(
            spec,
            Decline::UnmappedCharacterCode,
            "custom /g1 /g2 without ToUnicode",
        );
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td (AB) Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.first_char = Some(65);
        spec.last_char = Some(66);
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![65.into(), Object::Name(b"A".to_vec())],
        }));
        assert_declines(
            spec,
            Decline::UnmappedCharacterCode,
            "code outside Differences must not guess StandardEncoding",
        );
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td (A) Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.first_char = Some(65);
        spec.last_char = Some(65);
        spec.widths = Some(vec![600.into()]);
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => vec![65.into(), Object::Name(b"G41".to_vec())],
        }));
        assert_declines(
            spec,
            Decline::UnmappedCharacterCode,
            "identity-difference /G41 must not be guessed on Type3",
        );
    }
    {
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td (A) Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.to_unicode = None;
        spec.first_char = Some(65);
        spec.last_char = Some(65);
        spec.widths = Some(vec![600.into()]);
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => vec![65.into(), Object::Name(b".notdef".to_vec())],
        }));
        assert_declines(
            spec,
            Decline::UnmappedCharacterCode,
            ".notdef in Type3 Differences masks BaseEncoding",
        );
    }
    {
        let partial_cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
            1 begincodespacerange <00> <FF> endcodespacerange \
            1 beginbfchar <01> <0048> endbfchar endcmap end end";
        let mut spec =
            Type3TestSpec::with_to_unicode(b"BT /F1 12 Tf 72 700 Td <0102> Tj ET", partial_cmap);
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![
                1.into(),
                Object::Name(b"g1".to_vec()),
                Object::Name(b"alpha".to_vec()),
            ],
        }));
        assert_declines(
            spec,
            Decline::UnmappedCharacterCode,
            "partial ToUnicode missing rendered code declines",
        );
    }

    // 8. Over-budget /Differences and glyph budget fail closed.
    {
        let mut big_diff = vec![Object::Integer(0)];
        for _ in 0..=MAX_DIFFERENCES_LEN {
            big_diff.push(Object::Name(b"A".to_vec()));
        }
        let mut spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <01> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        spec.encoding = Some(Object::Dictionary(dictionary! {
            "Type" => "Encoding",
            "Differences" => big_diff,
        }));
        assert_declines(spec, Decline::BudgetExceeded, "over-budget Differences");
    }
    {
        let spec = Type3TestSpec::with_to_unicode(
            b"BT /F1 12 Tf 72 700 Td <01020102> Tj ET",
            TYPE3_BASIC_TO_UNICODE,
        );
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
        assert_eq!(
            extract_page_content(
                &pdf,
                page_id,
                &TextOptions::default(),
                Limits {
                    max_glyphs: 3,
                    ..Limits::PRODUCTION
                },
            ),
            Err(Decline::BudgetExceeded)
        );
    }
}

// ---------------------------------------------------------------------------
// 11. Simple Type1 / TrueType Absent BaseEncoding, Flags & Partial ToUnicode
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum SimpleDesc {
    Absent,
    NoFlags,
    NullFlags,
    Flags(i64),
    FlagsNullFile(i64, &'static str),
    Emb(&'static str, Option<i64>),
}

#[derive(Clone, Copy, Debug)]
enum SimpleEnc<'a> {
    Absent,
    Empty,
    Name(&'static str),
    Diffs(&'a [(i64, &'a [u8])]),
    BaseDiffs(&'static str, &'a [(i64, &'a [u8])]),
}

#[derive(Clone, Copy, Debug)]
struct SimpleFontSpec<'a> {
    subtype: &'static str,
    base_font: &'static str,
    desc: SimpleDesc,
    enc: SimpleEnc<'a>,
    to_unicode: &'a [(u8, u16)],
}

impl<'a> SimpleFontSpec<'a> {
    const fn new(subtype: &'static str, base_font: &'static str) -> Self {
        Self {
            subtype,
            base_font,
            desc: SimpleDesc::Absent,
            enc: SimpleEnc::Absent,
            to_unicode: &[],
        }
    }
    const fn desc(self, desc: SimpleDesc) -> Self {
        Self { desc, ..self }
    }
    const fn enc(self, enc: SimpleEnc<'a>) -> Self {
        Self { enc, ..self }
    }
    const fn tu(self, to_unicode: &'a [(u8, u16)]) -> Self {
        Self { to_unicode, ..self }
    }
}

const EMB_TT32: SimpleDesc = SimpleDesc::Emb("FontFile2", Some(32));
const TU_A: &[(u8, u16)] = &[(0x41, 0x0041)];
const TU_FI: &[(u8, u16)] = &[(0x01, 0xFB01)];

fn single_byte_tounicode(entries: &[(u8, u16)]) -> Vec<u8> {
    const HDR: &str = "begincmap 1 begincodespacerange <00> <FF> endcodespacerange";
    let mut s = format!("{HDR} {} beginbfchar", entries.len());
    for &(c, u) in entries {
        s.push_str(&format!(" <{c:02X}> <{u:04X}>"));
    }
    format!("{s} endbfchar endcmap").into_bytes()
}

fn build_simple_font_page(spec: SimpleFontSpec<'_>, tj: &str) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let mut font = dictionary! {
        "Type" => "Font", "Subtype" => spec.subtype, "BaseFont" => spec.base_font,
        "FirstChar" => 0, "LastChar" => 255, "Widths" => vec![Object::Integer(500); 256],
    };
    if !matches!(spec.desc, SimpleDesc::Absent) {
        let mut fd = dictionary! { "Type" => "FontDescriptor", "FontName" => spec.base_font };
        match spec.desc {
            SimpleDesc::Absent | SimpleDesc::NoFlags => {}
            SimpleDesc::NullFlags => fd.set("Flags", Object::Null),
            SimpleDesc::Flags(f) => fd.set("Flags", f),
            SimpleDesc::FlagsNullFile(f, k) => {
                fd.set("Flags", f);
                fd.set(k, Object::Null);
            }
            SimpleDesc::Emb(k, flags) => {
                if let Some(f) = flags {
                    fd.set("Flags", f);
                }
                let ff = Stream::new(dictionary! {}, b"dummy-font".to_vec());
                fd.set(k, doc.add_object(ff));
            }
        }
        font.set("FontDescriptor", doc.add_object(fd));
    }
    match spec.enc {
        SimpleEnc::Absent => {}
        SimpleEnc::Empty => font.set("Encoding", dictionary! { "Type" => "Encoding" }),
        SimpleEnc::Name(name) => font.set("Encoding", name),
        SimpleEnc::Diffs(diffs) | SimpleEnc::BaseDiffs(_, diffs) => {
            let arr: Vec<Object> = diffs
                .iter()
                .flat_map(|&(c, g)| [Object::Integer(c), Object::Name(g.to_vec())])
                .collect();
            let mut enc = dictionary! { "Type" => "Encoding", "Differences" => arr };
            if let SimpleEnc::BaseDiffs(base, _) = spec.enc {
                enc.set("BaseEncoding", base);
            }
            font.set("Encoding", enc);
        }
    }
    if !spec.to_unicode.is_empty() {
        let cmap = Stream::new(dictionary! {}, single_byte_tounicode(spec.to_unicode));
        font.set("ToUnicode", doc.add_object(cmap));
    }
    let font_id = doc.add_object(font);
    let content = format!("BT /F1 12 Tf 72 720 Td {tj} Tj ET");
    build_single_page_with_font(font_id, content.as_bytes(), &mut doc)
}

fn assert_simple_text(spec: SimpleFontSpec<'_>, tj: &str, opts: &TextOptions, want: &str) {
    let (bytes, page_id) = build_simple_font_page(spec, tj);
    let got = joined_text(&open_and_read_json(&bytes, page_id, opts));
    assert_eq!(got, want, "{spec:?} {tj}");
}

fn assert_declines(bytes: &[u8], page_id: ObjectId, expected: Decline, label: &str) {
    let pdf = SourcePdf::open_plaintext(bytes, bytes.len() as u64).unwrap();
    let opts = TextOptions::default();
    let res = extract_page_content(&pdf, page_id, &opts, Limits::PRODUCTION);
    let raw = read_page_text(&pdf, page_id, &opts).unwrap();
    assert_eq!(res, Err(expected), "{label}");
    assert_eq!(raw, b"null", "{label}");
}

#[test]
fn named_glyphs_retain_exact_ligatures_and_adobe_mappings() {
    for (name, expected) in [
        ("controlNULL", "\0"),
        ("arrowvertex", "\u{F8E6}"),
        ("braceex", "\u{F8F4}"),
        ("braceleftmid", "\u{F8F2}"),
        ("bracerightmid", "\u{F8FD}"),
        ("dotlessj", "\u{F6BE}"),
        ("parenleftex", "\u{F8EC}"),
        ("parenrightex", "\u{F8F7}"),
        ("f_f", "ﬀ"),
        ("f_i", "ﬁ"),
        ("f_l", "ﬂ"),
        ("f_f_i", "ﬃ"),
        ("f_f_l", "ﬄ"),
        ("f_h", "fh"),
        ("f_t", "ft"),
        ("T_h", "Th"),
        ("Euro.oldstyle", "€"),
        ("uni00410042", "AB"),
        ("u1F600", "😀"),
        ("uniD83DDE00", "😀"),
        ("dalethatafpatah", "\u{05D3}\u{05B2}"),
        ("dalethatafpatahhebrew", "\u{05D3}\u{05B2}"),
        ("lamedholamdagesh", "\u{05DC}\u{05B9}\u{05BC}"),
        ("hamzadammaarabic", "\u{0621}\u{064F}"),
        ("rehyehaleflamarabic", "\u{0631}\u{FEF3}\u{FE8E}\u{0644}"),
    ] {
        assert_eq!(
            fonts::resolve_glyph_name(name.as_bytes()).as_deref(),
            Some(expected),
            "{name}"
        );
    }
    for name in [
        "",
        ".notdef",
        "uniD800",
        "uniDFFF",
        "u0041Z",
        "A__B",
        "daletmissinghebrew",
    ] {
        assert_eq!(fonts::resolve_glyph_name(name.as_bytes()), None, "{name}");
    }
}

#[test]
fn compact_unicode_and_numeric_glyphs_respect_explicit_base_and_tounicode() {
    use SimpleEnc::BaseDiffs;
    let opts = TextOptions {
        disable_normalization: true,
        ..TextOptions::default()
    };
    let spec = SimpleFontSpec::new("Type1", "Custom");
    let names = &[
        (128, b"uni0080".as_slice()),
        (129, b"u0081"),
        (130, b"u0082"),
    ];
    assert_simple_text(
        spec.enc(BaseDiffs("MacRomanEncoding", names)),
        "<8081>",
        &opts,
        "ÄÅ",
    );
    let ansi = spec.enc(BaseDiffs("WinAnsiEncoding", names));
    assert_simple_text(ansi, "<8082>", &opts, "€‚");
    assert_simple_text(ansi.tu(&[(128, 0x03b1)]), "<8082>", &opts, "α‚");
    let hex = spec.enc(BaseDiffs(
        "WinAnsiEncoding",
        &[(65, b"C41"), (74, b"C4A"), (75, b"c4b")],
    ));
    assert_simple_text(hex, "<414A4B>", &opts, "AJK");
    let (bytes, page) = build_type3_single_page_pdf(Type3TestSpec {
        first_char: Some(128),
        last_char: Some(129),
        to_unicode: None,
        encoding: Some(Object::Dictionary(dictionary! {
            "BaseEncoding" => "MacRomanEncoding",
            "Differences" => vec![128.into(),Object::Name(b"uni0080".to_vec()),Object::Name(b"u0081".to_vec())],
        })),
        ..Type3TestSpec::with_to_unicode(b"BT /F1 12 Tf 72 720 Td <8081> Tj ET", b"")
    });
    assert_eq!(joined_text(&open_and_read_json(&bytes, page, &opts)), "ÄÅ");
    for (code, name) in [
        (1, b"G+1".as_slice()),
        (1, b"C+1"),
        (65, b"C41"),
        (65, b"G42"),
        (65, b"c4x"),
    ] {
        let names = [(code, name)];
        let (bytes, page) = build_simple_font_page(
            spec.enc(BaseDiffs("WinAnsiEncoding", &names)),
            &format!("<{code:02X}>"),
        );
        assert_declines(
            &bytes,
            page,
            Decline::UnmappedCharacterCode,
            "unverified numeric glyph",
        );
    }
}

#[test]
fn multi_scalar_rtl_glyphs_keep_marks_on_their_own_letters_and_one_advance() {
    for (left, right, want) in [
        (
            "dalethatafpatahhebrew",
            "qofholam",
            "\u{05E7}\u{05B9}\u{05D3}\u{05B2}",
        ),
        (
            "hamzadammaarabic",
            "hamzasukunarabic",
            "\u{0621}\u{0652}\u{0621}\u{064F}",
        ),
    ] {
        let names = [(1, left.as_bytes()), (2, right.as_bytes())];
        let spec = SimpleFontSpec::new("Type1", "Custom").enc(SimpleEnc::Diffs(&names));
        let (bytes, page) = build_simple_font_page(spec, "<0102>");
        let value = open_and_read_json(&bytes, page, &TextOptions::default());
        assert_eq!(joined_text(&value), want);
        assert_eq!(value["items"][0]["dir"], "rtl");
        assert_eq!(value["items"][0]["width"], 12.0);
    }
}

#[test]
fn rtl_glyph_sequences_stay_logical_inside_mixed_runs_after_normalization() {
    let names = [
        (1, b"f_f_i".as_slice()),
        (2, b"qofholam"),
        (3, b"dalethatafpatah"),
        (4, b"lammeemjeeminitialarabic"),
    ];
    let spec =
        SimpleFontSpec::new("Type1", "Custom").enc(SimpleEnc::BaseDiffs("WinAnsiEncoding", &names));
    assert_simple_text(
        spec,
        "<41420102034344>",
        &TextOptions::default(),
        "ABffi\u{05D3}\u{05B2}\u{05E7}\u{05B9}CD",
    );
    assert_simple_text(
        spec,
        "<04>",
        &TextOptions::default(),
        "\u{FEDF}\u{FEE4}\u{FEA0}",
    );
}

#[test]
fn rtl_tounicode_strings_follow_the_visual_order_of_the_text_run() {
    let mut doc = Document::with_version("1.7");
    let font = add_type0_identity_h(
        &mut doc,
        "Visual",
        600,
        vec![],
        b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange
          2 beginbfchar <0001> <05DD05D5> <0002> <05DC05E9> endbfchar endcmap",
    );
    let (bytes, page) =
        build_single_page_with_font(font, b"BT /F1 12 Tf 72 720 Td <00010002> Tj ET", &mut doc);
    let value = open_and_read_json(&bytes, page, &TextOptions::default());
    assert_eq!(joined_text(&value), "\u{05E9}\u{05DC}\u{05D5}\u{05DD}");
    assert_eq!(value["items"][0]["dir"], "rtl");
    assert!((value["items"][0]["width"].as_f64().unwrap() - 14.4).abs() < 1e-8);
}

#[test]
fn unicode_categories_follow_the_viewer_whitespace_and_format_rules() {
    use text_run::classify_glyph_text;
    assert!(classify_glyph_text("\u{FEFF}").is_whitespace);
    assert!(!classify_glyph_text("\u{FEFF}").is_invisible_format_mark);
    assert!(!classify_glyph_text("\u{85}").is_whitespace);
    for text in ["\u{0600}", "\u{070F}", "\u{08E2}", "\u{FFF9}"] {
        assert!(classify_glyph_text(text).is_invisible_format_mark);
    }
    assert!(!classify_glyph_text("\u{2065}").is_invisible_format_mark);
}

#[test]
fn simple_encoding_absent_base_descriptor_flags_and_partial_tounicode_match_pdfjs() {
    use SimpleDesc::{Absent, Emb, Flags, FlagsNullFile, NoFlags, NullFlags};
    use SimpleEnc::{Diffs, Empty, Name};
    use SimpleFontSpec as S;

    let raw = TextOptions {
        disable_normalization: true,
        ..TextOptions::default()
    };
    let check = |spec: S<'_>, tj: &str, want: &str| assert_simple_text(spec, tj, &raw, want);
    let arial = S::new("TrueType", "ArialMT");
    let tt_body = S::new("TrueType", "ABCDEF+BodyFont").desc(EMB_TT32);

    // 1. Unembedded TrueType descriptor flag selection (matching PDF.js 6.3.323).
    const STD_RAW: &str = "\u{2019}A\u{2018}\u{00D8}";
    const WIN_RAW: &str = "'A`\u{20AC}\u{00E9}";
    for (desc, tj, want) in [
        (Absent, "<274160E9>", STD_RAW),
        (NoFlags, "<27416080E9>", WIN_RAW),
        (NullFlags, "<27416080E9>", WIN_RAW),
        (FlagsNullFile(0, "FontFile2"), "<27416080E9>", WIN_RAW),
        (Flags(32), "<274160E9>", STD_RAW),
    ] {
        check(arial.desc(desc), tj, want);
    }
    let flags36_fi = arial.desc(Flags(36)).enc(Diffs(&[(1, b"fi")]));
    check(flags36_fi, "<01274160>", "\u{FB01}\u{2019}A\u{2018}");

    // 2. Embedded TrueType (/FontFile2) /Differences without /BaseEncoding or /ToUnicode.
    const TT_STD: &str = "\u{FB02}AB \u{2019}\u{2018}";
    const TT_WIN: &str = "\u{FB02}AB '`\u{20AC}";
    let spec = S::new("TrueType", "ABCDEF+DejaVuSans");
    let dejavu = spec.enc(Diffs(&[(2, b"fl"), (65, b".notdef")]));
    for (flags, tj, want) in [
        (Some(32), "<024142202760>", TT_STD),
        (Some(0), "<02414220276080>", TT_WIN),
        (None, "<02414220276080>", TT_WIN),
        (Some(36), "<024142202760>", TT_STD),
    ] {
        check(dejavu.desc(Emb("FontFile2", flags)), tj, want);
    }

    // 3. Embedded Type1/TrueType /Differences (no /BaseEncoding) + partial /ToUnicode.
    const DIFF_STD: &str = "\u{FB01}\u{FB02}XB \u{2019}\u{2018}";
    const DIFF_WIN: &str = "\u{FB01}\u{FB02}XB '`\u{20AC}";
    let fl = Diffs(&[(2, b"fl")]);
    for (sub, ff, flags, tj, want) in [
        ("Type1", "FontFile", 32, "<01024142202760>", DIFF_STD),
        ("Type1", "FontFile3", 0, "<01024142202760>", DIFF_STD),
        ("TrueType", "FontFile2", 32, "<01024142202760>", DIFF_STD),
        ("TrueType", "FontFile2", 0, "<0102414220276080>", DIFF_WIN),
    ] {
        let base = S::new(sub, "ABCDEF+BodyFont").desc(Emb(ff, Some(flags)));
        check(base.enc(fl).tu(&[(0x01, 0xFB01), (0x41, 0x58)]), tj, want);
    }

    // 4. Partial /ToUnicode with absent or empty /Encoding on printable ASCII & benign punctuation.
    const ASCII_TU: &[(u8, u16)] = &[(0x01, 0xFB01), (0x41, 0x41), (0x61, 0x61)];
    const PUNCT_TU: &[(u8, u16)] = &[(0x20, 0xA0), (0x27, 0x2019), (0x2D, 0x2212), (0x41, 0x41)];
    let t1_empty = S::new("Type1", "ABCDEF+BodyFont").desc(Emb("FontFile", Some(32)));
    let t1_empty = t1_empty.enc(Empty);
    for (spec, tj, want) in [
        (tt_body.tu(ASCII_TU), "<01414220612760>", "\u{FB01}AB a'`"),
        (t1_empty.tu(ASCII_TU), "<01414220612760>", "\u{FB01}AB a'`"),
        (arial.tu(TU_FI), "<014142202760>", "\u{FB01}AB '`"),
        (tt_body.tu(PUNCT_TU), "<4127202D42>", "A\u{2019} \u{2212}B"),
    ] {
        check(spec, tj, want);
    }

    // 5. Named encoding boundary codes and public Type1 fixtures without /Encoding.
    const WIN_B: &str = "'`\u{2022}\u{20AC}\u{2022} -\u{00E9}";
    const MAC_B: &str = "'`\u{00C4}\u{00E9}\u{2020}\u{2260} \u{00C8}\u{F8FF}";
    const STD_B: &str = "\u{2019}\u{2018}\u{00A1}\u{00D8}";
    for (enc_name, tj, want) in [
        ("WinAnsiEncoding", "<27607F8081A0ADE9>", WIN_B),
        ("MacRomanEncoding", "<2760808EA0ADCAE9F0>", MAC_B),
        ("StandardEncoding", "<2760A1E9>", STD_B),
    ] {
        check(S::new("Type1", "Helvetica").enc(Name(enc_name)), tj, want);
    }

    let query = br#"{"kind":"text","pageNumber":1,"options":{}}"#;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    for (rel, want) in [
        (
            "electron/restricted-markup/Highlight-132.pdf",
            "Marked sentence page 1",
        ),
        ("pdf-text/s2-crop-boundary.pdf", "INSIDE_100\nX"),
        (
            "public-malformed-viewport.pdf",
            "Public malformed viewport probe",
        ),
    ] {
        let b = std::fs::read(root.join(rel)).unwrap();
        let out = crate::pdf_source::read_viewer_data(&b[..], b.len() as u64, query).unwrap();
        let env: Value = serde_json::from_slice(&out).unwrap();
        let json = &env["content"];
        assert_eq!(env["kind"], "text", "{rel}");
        assert_eq!(joined_text(json), want, "{rel}");
        let style = json["styles"].as_object().unwrap().values().next().unwrap();
        assert_eq!(style["fontFamily"], "sans-serif");
        for (k, v) in [("ascent", 0.718), ("descent", -0.207)] {
            assert_approx(style[k].as_f64().unwrap(), v, &format!("Helvetica {k}"));
        }
    }
}

#[test]
fn simple_encoding_declines_ambiguous_custom_symbolic_control_and_unverified_fallbacks() {
    use SimpleDesc::{Emb, Flags};
    use SimpleEnc::{Diffs, Empty, Name};
    use SimpleFontSpec as S;

    let err_unmapped = Decline::UnmappedCharacterCode;
    let decline = |spec: S<'_>, tj: &str, expected: Decline| {
        let (bytes, page_id) = build_simple_font_page(spec, tj);
        assert_declines(&bytes, page_id, expected, &format!("{spec:?} {tj}"));
    };
    let unmapped = |spec: S<'_>, tj: &str| decline(spec, tj, err_unmapped);
    let tt = |b| S::new("TrueType", b);
    let t1 = |b| S::new("Type1", b);
    let emb = |b| tt(b).desc(EMB_TT32);

    // 1. Embedded Type1 (/FontFile, /FontFile3) or TrueType (/FontFile3) + /Differences:
    //    /Differences code succeeds with default normalization, unmapped code declines.
    let fi_diff = Diffs(&[(1, b"fi")]);
    for (sub, ff) in [
        ("Type1", "FontFile"),
        ("Type1", "FontFile3"),
        ("TrueType", "FontFile3"),
    ] {
        let base = S::new(sub, "ABCDEF+CustomT1").enc(fi_diff);
        let spec = base.desc(Emb(ff, Some(32)));
        assert_simple_text(spec, "<01>", &TextOptions::default(), "fi");
        unmapped(spec, "<0141>");
    }

    // 2. Embedded empty /Encoding dict & symbolic unembedded fonts without /Encoding or /ToUnicode.
    for (spec, tj) in [
        (emb("ABCDEF+Custom").enc(Empty), "(ABC)"),
        (tt("ArialMT").desc(Flags(4)), "(A)"),
        (tt("ArialMT").desc(Flags(36)), "(A)"),
        (tt("Wingdings"), "(A)"),
        (tt("ABCDEF+MT-Extra").desc(Flags(32)), "(A)"),
    ] {
        decline(spec, tj, Decline::UnsupportedEncoding);
    }

    // 3. Partial /ToUnicode without /Encoding (or unknown named /Encoding) declines unmapped codes:
    //    remapped ASCII, shifted/low-byte GID subsets, zero ASCII evidence, symbolic/Symbol,
    //    control codes (0x02, 0x7F), ambiguous high bytes (0x80, 0xE9), unknown named /Encoding.
    const TU_SHIFT: &[(u8, u16)] = &[(0x21, 0x54), (0x22, 0x68)];
    const TU_LOW: &[(u8, u16)] = &[(0x01, 0x48), (0x02, 0x69), (0x41, 0x41)];
    let body = emb("ABCDEF+Body");
    let sym4 = tt("ABCDEF+SymCustom").desc(Emb("FontFile2", Some(4)));
    let emb_sym = t1("ABCDEF+Symbol").desc(Emb("FontFile", Some(32)));
    let helv_unk = t1("Helvetica").enc(Name("CustomEnc"));
    for (spec, tj) in [
        (emb("ABCDEF+Custom").tu(&[(0x41, 0x58)]), "<4142>"),
        (emb("ABCDEF+Subset").tu(TU_SHIFT), "<212223>"),
        (emb("ABCDEF+Subset").tu(TU_LOW), "<010220>"),
        (emb("ABCDEF+Custom").tu(TU_FI), "<0141>"),
        (sym4.tu(TU_A), "<4142>"),
        (emb_sym.tu(TU_A), "<4162>"),
        (t1("Symbol").tu(TU_A), "<4162>"),
        (tt("ArialMT").tu(TU_FI), "<01E9>"),
        (helv_unk.tu(TU_A), "<4142>"),
    ] {
        unmapped(spec, tj);
    }
    for tj in ["<4102>", "<417F>", "<4180>"] {
        unmapped(body.tu(TU_A), tj);
    }

    // 4. /Differences unknown glyph names or Gxx/Cnnn without explicit BaseEncoding decline.
    for (code, glyph, tu) in [
        (65, b"CustomGlyph".as_slice(), &[][..]),
        (65, b"CustomGlyph".as_slice(), &[(0x42, 0x42)][..]),
        (67, b"G43".as_slice(), &[][..]),
        (68, b"C068".as_slice(), &[][..]),
    ] {
        let tj = format!("<{:02X}>", code as u8);
        unmapped(body.enc(Diffs(&[(code, glyph)])).tu(tu), &tj);
    }

    // 5. Type3 and Type0 with partial /ToUnicode must still decline unmapped printable ASCII.
    {
        let t3_cmap = single_byte_tounicode(TU_A);
        let spec = Type3TestSpec {
            first_char: Some(65),
            last_char: Some(66),
            widths: Some(vec![600.into(), 600.into()]),
            encoding: Some(Object::Name(b"WinAnsiEncoding".to_vec())),
            ..Type3TestSpec::with_to_unicode(b"BT /F1 12 Tf 72 700 Td (AB) Tj ET", &t3_cmap)
        };
        let (bytes, page_id) = build_type3_single_page_pdf(spec);
        assert_declines(&bytes, page_id, err_unmapped, "Type3 partial ToUnicode");
    }
    {
        let mut doc = Document::with_version("1.7");
        let f0 = add_type0_identity_h(
            &mut doc,
            "PartialType0",
            600,
            vec![],
            b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0041> <0041> endbfchar endcmap",
        );
        let (bytes, page_id) =
            build_single_page_with_font(f0, b"BT /F1 12 Tf 72 720 Td <00410042> Tj ET", &mut doc);
        assert_declines(
            &bytes,
            page_id,
            Decline::UnmappedCharacterCode,
            "Type0 partial ToUnicode must not fall back to ASCII",
        );
    }
}

// ---------------------------------------------------------------------------
// 12. Deferred Missing-Unicode Metrics Under Complete /ActualText Spans
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum AtEnc {
    Absent,
    Empty,
    Name(&'static [u8]),
    CustomBase(bool),
    BadBase,
    Int(i64),
}

fn assert_declines_at(
    bytes: &[u8],
    page_id: ObjectId,
    opts: &TextOptions,
    want: Decline,
    msg: &str,
) {
    let pdf = SourcePdf::open_plaintext(bytes, bytes.len() as u64).unwrap();
    let res = extract_page_content(&pdf, page_id, opts, Limits::PRODUCTION);
    assert_eq!(res, Err(want), "{msg}");
    assert_eq!(
        read_page_text(&pdf, page_id, opts).unwrap(),
        b"null",
        "{msg}"
    );
}

fn build_embedded_simple_pdf(
    sub: &str,
    ff_key: &str,
    enc: AtEnc,
    widths: Option<&[i64]>,
    stream: &[u8],
) -> (Vec<u8>, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let ff = doc.add_object(Stream::new(dictionary! {}, b"dummy-font".to_vec()));
    let fd = doc.add_object(dictionary! {
        "Type" => "FontDescriptor", "FontName" => "ABCDEF+CustomSimple", "Flags" => 32, ff_key => ff,
    });
    let mut font = dictionary! {
        "Type" => "Font", "Subtype" => sub, "BaseFont" => "ABCDEF+CustomSimple", "FontDescriptor" => fd,
    };
    if let Some(ws) = widths {
        let w = ws.iter().map(|&n| Object::Integer(n)).collect::<Vec<_>>();
        font.set("FirstChar", 1);
        font.set("LastChar", ws.len() as i64);
        font.set("Widths", w);
    }
    let enc_obj = match enc {
        AtEnc::Absent => None,
        AtEnc::Empty => Some(Object::Dictionary(dictionary! { "Type" => "Encoding" })),
        AtEnc::Name(n) => Some(Object::Name(n.to_vec())),
        AtEnc::CustomBase(valid) => {
            let diffs = if valid {
                vec![1.into(), Object::Name(b"A".to_vec())]
            } else {
                vec![Object::Name(b"A".to_vec())]
            };
            let d = dictionary! { "Type" => "Encoding", "BaseEncoding" => "CustomBase", "Differences" => diffs };
            Some(Object::Dictionary(d))
        }
        AtEnc::BadBase => Some(Object::Dictionary(
            dictionary! { "Type" => "Encoding", "BaseEncoding" => 99 },
        )),
        AtEnc::Int(n) => Some(Object::Integer(n)),
    };
    if let Some(obj) = enc_obj {
        font.set("Encoding", obj);
    }
    let f1 = doc.add_object(font);
    build_single_page_with_font(f1, stream, &mut doc)
}

fn add_identity_type0(doc: &mut Document, base: &str, csi: Object) -> ObjectId {
    let cid = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => base,
        "CIDSystemInfo" => csi, "DW" => 500,
    });
    doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => base,
        "Encoding" => "Identity-H", "DescendantFonts" => vec![cid.into()],
    })
}

fn assert_single_at_item(
    bytes: &[u8],
    page_id: ObjectId,
    opts: &TextOptions,
    want: (&str, &str, f64, f64, f64, f64),
    label: &str,
) {
    let (s, dir, w, h, x, y) = want;
    let json = open_and_read_json(bytes, page_id, opts);
    let items = json["items"].as_array().unwrap();
    let item = &items[0];
    assert_eq!(items.len(), 1, "{label}");
    assert_eq!(item["str"], s, "{label}");
    assert_eq!(item["dir"], dir, "{label}");
    assert_eq!(item["actualText"], true, "{label}");
    assert_approx(item["width"].as_f64().unwrap(), w, label);
    assert_approx(item["height"].as_f64().unwrap(), h, label);
    assert_approx(item["transform"][4].as_f64().unwrap(), x, label);
    assert_approx(item["transform"][5].as_f64().unwrap(), y, label);
}

#[test]
fn actual_text_allows_missing_unicode_metrics_only_inside_complete_spans() {
    use AtEnc::{Absent, CustomBase, Empty, Name};
    let at_opts = TextOptions {
        apply_actual_text: true,
        ..TextOptions::default()
    };
    let enc_err = Decline::UnsupportedEncoding;
    let ints = |xs: &[i64]| -> Object {
        xs.iter()
            .map(|&n| Object::Integer(n))
            .collect::<Vec<_>>()
            .into()
    };

    // 1. Type0 /Identity-H and /Identity-V + Adobe-Identity without /ToUnicode.
    let mut spec_h = CjkType0TestSpec::new(
        "ABCDEF+CustomCID",
        b"Identity-H",
        Some(("Adobe", "Identity", 0)),
        b"BT /FCjk 12 Tf 72 720 Td /Span << /ActualText (Hello) >> BDC <00010002> Tj EMC ET",
    );
    spec_h.w = Some(vec![1.into(), ints(&[500, 700])]);
    let mut spec_v = CjkType0TestSpec::new(
        "ABCDEF+CustomVert",
        b"Identity-V",
        Some(("Adobe", "Identity", 0)),
        b"BT /FCjk 20 Tf 200 700 Td /Span << /ActualText (Vert) >> BDC <00010002> Tj EMC ET",
    );
    spec_v.dw2 = Some(vec![880.into(), (-1000).into()]);
    spec_v.w2 = Some(vec![1.into(), ints(&[-600, 500, 880, -800, 500, 880])]);
    for (lbl, mut spec, want) in [
        ("IdH", spec_h, ("Hello", "ltr", 14.4, 12.0, 72.0, 720.0)),
        ("IdV", spec_v, ("Vert", "ttb", 20.0, 28.0, 200.0, 700.0)),
    ] {
        spec.cid_subtype = "CIDFontType2";
        let (bytes, page_id) = build_cjk_type0_single_page_pdf(spec);
        assert_declines(&bytes, page_id, enc_err, lbl);
        assert_single_at_item(&bytes, page_id, &at_opts, want, lbl);
    }

    // 2. Embedded simple fonts without /ToUnicode.
    let s_stream =
        b"BT /F1 10 Tf 72 720 Td /Span << /ActualText (Ligature) >> BDC <0102> Tj EMC ET";
    let simple_want = ("Ligature", "ltr", 10.0, 10.0, 72.0, 720.0);
    for (sub, ff, enc) in [
        ("TrueType", "FontFile2", Absent),
        ("TrueType", "FontFile2", Empty),
        ("Type1", "FontFile", Name(b"CustomEnc")),
        ("Type1", "FontFile3", CustomBase(true)),
    ] {
        let lbl = format!("{sub} {enc:?}");
        let (bytes, page_id) = build_embedded_simple_pdf(sub, ff, enc, Some(&[400, 600]), s_stream);
        assert_declines(&bytes, page_id, enc_err, &lbl);
        assert_single_at_item(&bytes, page_id, &at_opts, simple_want, &lbl);
    }

    // 3. Form XObject inheriting enclosing /ActualText, nested BMC, and empty /ActualText ().
    {
        let mut doc = Document::with_version("1.7");
        let csi = Object::Dictionary(dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        });
        let f1 = add_identity_type0(&mut doc, "ABCDEF+FormCID", csi);
        let form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "BBox" => ints(&[0, 0, 200, 100]),
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
            },
            b"BT /F1 12 Tf 72 720 Td /Sub BMC <00010002> Tj EMC ET".to_vec(),
        ));
        let ps = b"/Span << /ActualText (FromForm) >> BDC /Fm1 Do EMC \
            BT /F1 12 Tf 72 700 Td /Span << /ActualText () >> BDC <0003> Tj EMC ET";
        let content = doc.add_object(Stream::new(dictionary! {}, ps.to_vec()));
        let (pages_id, page_id) = (doc.new_object_id(), doc.new_object_id());
        let pages = dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 };
        let res = dictionary! {
            "Font" => dictionary! { "F1" => f1 }, "XObject" => dictionary! { "Fm1" => form },
        };
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let page = dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => ints(&[0, 0, 612, 792]),
            "Resources" => res, "Contents" => content,
        };
        doc.objects.insert(page_id, Object::Dictionary(page));
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert_declines(&bytes, page_id, enc_err, "Form ActualText off");
        let want = ("FromForm", "ltr", 12.0, 12.0, 72.0, 720.0);
        assert_single_at_item(&bytes, page_id, &at_opts, want, "Form ActualText");
    }

    // 4. Public fixture short-hebrew.pdf via op54: stripping /ToUnicode matches original output
    //    under applyActualText=true and returns unsupported when applyActualText=false.
    let fix = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/semtext/short-hebrew.pdf");
    let orig_bytes = std::fs::read(fix).unwrap();
    let read_op54 = |bytes: &[u8], apply: bool| -> Value {
        let req = format!(
            r#"{{"kind":"text","pageNumber":1,"options":{{"textBox":"media","applyActualText":{apply},"includeAnnotationText":true,"disableNormalization":true}}}}"#
        );
        let raw = crate::pdf_source::read_viewer_data(bytes, bytes.len() as u64, req.as_bytes());
        serde_json::from_slice(&raw.unwrap()).unwrap()
    };
    let orig_env = read_op54(&orig_bytes, true);
    assert_eq!(orig_env["kind"], "text");

    let mut stripped = Document::load_mem(&orig_bytes).unwrap();
    for obj in stripped.objects.values_mut() {
        if let Object::Dictionary(d) = obj {
            if d.get(b"Subtype").ok().and_then(|v| v.as_name().ok()) == Some(b"Type0") {
                d.remove(b"ToUnicode");
            }
        }
    }
    let mut stripped_bytes = Vec::new();
    stripped.save_to(&mut stripped_bytes).unwrap();

    assert_eq!(read_op54(&stripped_bytes, false)["kind"], "unsupported");
    let stripped_env = read_op54(&stripped_bytes, true);
    assert_eq!(stripped_env["kind"], "text");
    assert_eq!(
        stripped_env["content"]["items"],
        orig_env["content"]["items"]
    );
    let item = &stripped_env["content"]["items"][0];
    assert_eq!(item["actualText"], true);
    assert_eq!(item["dir"], "rtl");
    assert_eq!(item["str"], "הַקְּדֻשָּׁה וְהַטָּהֳרָה");
    assert_approx(
        item["width"].as_f64().unwrap(),
        44.50887,
        "short-hebrew width",
    );
}

#[test]
fn actual_text_deferred_unicode_stays_strict_outside_span_and_on_malformed_inputs() {
    use AtEnc::{Absent, BadBase, CustomBase, Int};
    use Decline::{InvalidNesting, MalformedOperator, UnsupportedEncoding, UnsupportedFontMetrics};
    let at_opts = TextOptions {
        apply_actual_text: true,
        ..TextOptions::default()
    };
    let enc_err = UnsupportedEncoding;

    // 1. Type0 scope transitions, outside-span glyphs, non-string /ActualText, and byte bounds.
    for (body, want) in [
        (
            "/Span << /ActualText (Ok) >> BDC <0001> Tj EMC <0002> Tj",
            enc_err,
        ),
        (
            "<0001> Tj /Span << /ActualText (Ok) >> BDC <0002> Tj EMC",
            enc_err,
        ),
        ("/Span << /ActualText 42 >> BDC <0001> Tj EMC", enc_err),
        (
            "/Span << /ActualText (Open) >> BDC <0001> Tj",
            InvalidNesting,
        ),
        (
            "/Span << /ActualText (BadBytes) >> BDC <00> Tj EMC",
            MalformedOperator,
        ),
    ] {
        let stream = format!("BT /FCjk 12 Tf 72 720 Td {body} ET");
        let mut spec = CjkType0TestSpec::new(
            "ABCDEF+CustomCID",
            b"Identity-H",
            Some(("Adobe", "Identity", 0)),
            stream.as_bytes(),
        );
        spec.cid_subtype = "CIDFontType2";
        let (bytes, page_id) = build_cjk_type0_single_page_pdf(spec);
        assert_declines_at(&bytes, page_id, &at_opts, want, body);
    }

    // 2. Simple font edge cases: outside-span unknown BaseEncoding, malformed Encoding/BaseEncoding/
    //    Differences, and missing Widths.
    let at = b"BT /F1 12 Tf 72 720 Td /Span << /ActualText (Ok) >> BDC <01> Tj EMC ET".as_slice();
    let plain = b"BT /F1 12 Tf 72 720 Td <01> Tj ET".as_slice();
    for (enc, has_w, stream, want) in [
        (CustomBase(true), true, plain, enc_err),
        (Int(42), true, at, enc_err),
        (CustomBase(false), true, at, enc_err),
        (BadBase, true, at, enc_err),
        (Absent, false, at, UnsupportedFontMetrics),
    ] {
        let lbl = format!("{enc:?} widths={has_w}");
        let w = has_w.then_some([500_i64].as_slice());
        let (bytes, page_id) = build_embedded_simple_pdf("TrueType", "FontFile2", enc, w, stream);
        assert_declines_at(&bytes, page_id, &at_opts, want, &lbl);
    }

    // 3. Mismatched predefined CJK CMap and malformed /CIDSystemInfo inside /ActualText.
    let cjk_stream = b"BT /FCjk 20 Tf 72 700 Td /Span << /ActualText (CJK) >> BDC <4E2D> Tj EMC ET";
    let cjk_spec = CjkType0TestSpec::new(
        "STSong-Light",
        b"UniGB-UCS2-H",
        Some(("Adobe", "Identity", 0)),
        cjk_stream,
    );
    let (bytes, page_id) = build_cjk_type0_single_page_pdf(cjk_spec);
    assert_declines_at(&bytes, page_id, &at_opts, enc_err, "mismatched CJK CMap");

    let bad_reg =
        dictionary! { "Registry" => 123, "Ordering" => Object::string_literal("Identity") };
    let cid_at = b"BT /F1 12 Tf 72 720 Td /Span << /ActualText (Ok) >> BDC <0001> Tj EMC ET";
    for (lbl, bad_csi) in [
        ("non-dict CSI", Object::Integer(123)),
        ("non-string CSI Registry", Object::Dictionary(bad_reg)),
    ] {
        let mut doc = Document::with_version("1.7");
        let f1 = add_identity_type0(&mut doc, "ABCDEF+BadCSI", bad_csi);
        let (bytes, page_id) = build_single_page_with_font(f1, cid_at, &mut doc);
        assert_declines_at(&bytes, page_id, &at_opts, enc_err, lbl);
    }

    // 4. Public negative fixtures without /ActualText still decline under apply_actual_text=true.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/interop/print-semitic");
    for file in [
        "hebrew-reference.pdf",
        "hebrew-punctuation-reference.pdf",
        "syriac-punctuation-reference.pdf",
    ] {
        let bytes = std::fs::read(dir.join(file)).unwrap();
        let (pdf, page_id) =
            crate::pdf_source::load_viewer_page_source(bytes.as_slice(), bytes.len() as u64, 1)
                .unwrap();
        assert_eq!(
            read_page_text(&pdf, page_id, &at_opts).unwrap(),
            b"null",
            "{file}"
        );
    }
}

// ---------------------------------------------------------------------------
// 13. Opt-in Mixed-Font Partial Extraction (`omitUnmappedText`)
// ---------------------------------------------------------------------------

const PARTIAL_AB_CMAP: &[u8] = b"begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange \
4 beginbfchar <0020> <0020> <0041> <0041> <0042> <0042> <0043> <0301> endbfchar endcmap";

// Text item, transform component, expected coordinate in points, tolerance.
type ExpectedCoordinate = (usize, usize, f64, f64);

fn op54_text(pdf: &[u8], opts: Value) -> Value {
    let q = serde_json::json!({ "kind": "text", "pageNumber": 1, "options": opts });
    let qb = serde_json::to_vec(&q).unwrap();
    let raw = crate::pdf_source::read_viewer_data(pdf, pdf.len() as u64, &qb).unwrap();
    serde_json::from_slice(&raw).unwrap()
}

fn check_partial(
    pdf: &[u8],
    opts: Value,
    want: &str,
    pts: &[ExpectedCoordinate],
) -> (Value, usize) {
    let env = op54_text(pdf, opts);
    let c = &env["content"];
    assert_eq!(env["kind"], "text");
    assert_eq!(c["hasUnmappedText"], true);
    assert_eq!(joined_text(c), want);
    let items: Vec<_> = c["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["str"].as_str().is_some_and(|s| !s.trim().is_empty()))
        .collect();
    for &(i, ax, exp, tol) in pts {
        let got = items[i]["transform"][ax].as_f64().unwrap();
        assert!((got - exp).abs() < tol, "{i}:{ax} got={got} want={exp}");
    }
    (c.clone(), items.len())
}

fn add_partial_type0(
    d: &mut Document,
    w: &[(i64, i64)],
    v: Option<i64>,
    tu: Option<&[u8]>,
) -> ObjectId {
    let mut ws = Vec::new();
    for &(c, n) in w {
        ws.extend([c.into(), vec![n.into()].into()]);
    }
    let csi = dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 };
    let mut cid = dictionary! { "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "MixedT0", "CIDSystemInfo" => csi, "DW" => if v.is_some() { 1000 } else { 600 }, "W" => ws };
    if let Some(vy) = v {
        cid.set("DW2", vec![880.into(), vy.into()]);
    }
    let cid_id = d.add_object(cid);
    let mut f = dictionary! { "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MixedT0", "Encoding" => if v.is_some() { "Identity-V" } else { "Identity-H" }, "DescendantFonts" => vec![cid_id.into()] };
    if let Some(b) = tu {
        let cmap_id = d.add_object(Stream::new(dictionary! {}, b.to_vec()));
        f.set("ToUnicode", cmap_id);
    }
    d.add_object(f)
}

fn mixed_pair() -> (Document, ObjectId, ObjectId) {
    let mut d = Document::with_version("1.7");
    let fm = add_partial_type0(&mut d, &[], None, Some(PARTIAL_AB_CMAP));
    let fu = add_partial_type0(&mut d, &[], None, None);
    (d, fm, fu)
}

#[test]
fn mixed_fonts_expose_only_verified_text_and_keep_strict_readers_unchanged() {
    use serde_json::json;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read_fix = |p| std::fs::read(root.join(p)).unwrap();
    let unsup = json!({"kind": "unsupported"});
    let ocr = json!({"textBox": "media", "applyActualText": true, "includeAnnotationText": true, "disableNormalization": true});
    // Public mixed-font reference: strict & OCR probe decline; opt-in emits only mapped "ABC"
    //    with `hasUnmappedText: true`, exact geometry, no leaked styles, and unread FontFile2.
    let bytes = read_fix("tests/fixtures/electron/interop/print-semitic/reference.pdf");
    assert_eq!(op54_text(&bytes, json!({})), unsup);
    assert_eq!(op54_text(&bytes, ocr.clone()), unsup);
    let view = json!({"includeMarkedContent": true, "disableNormalization": true, "textBox": "view", "omitUnmappedText": true});
    let (c, _) = check_partial(&bytes, view, "ABC", &[]);
    let all = c["items"].as_array().unwrap();
    let items: Vec<&Value> = all.iter().filter(|e| e.get("str").is_some()).collect();
    assert_eq!(items.len(), 1, "expected single ABC item, got {items:?}");
    let abc = items[0];
    assert_eq!(abc["str"], "ABC");
    assert_eq!(abc["dir"], "ltr");
    assert_eq!(abc["hasEOL"], false);
    assert_eq!(abc["fontName"], "f_11_0");
    assert!((abc["width"].as_f64().unwrap() - 41.01078).abs() < 1e-4);
    assert_approx(abc["height"].as_f64().unwrap(), 20.0, "abc height");
    for (i, w) in [20.0, 0.0, 0.0, 20.0, 136.0, 166.57617].iter().enumerate() {
        let got = abc["transform"][i].as_f64().unwrap();
        assert!((got - w).abs() < 1e-4, "trm[{i}]={got}");
    }
    assert_eq!(c["styles"].as_object().unwrap().len(), 1);
    let st = &c["styles"]["f_11_0"];
    assert_eq!(st["fontFamily"], "sans-serif");
    assert_eq!(st["vertical"], false);
    assert_approx(st["ascent"].as_f64().unwrap(), 0.928, "ascent");
    assert_approx(st["descent"].as_f64().unwrap(), -0.235, "descent");
    let (pdf, pid) =
        crate::pdf_source::load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).unwrap();
    let r = [100., 140., 220., 200.];
    let tgt = LinkTextTarget {
        rect: r,
        quads: vec![],
    };
    assert!(extract_link_captions(&pdf, pid, &[tgt]).is_none());
    for id in [(25, 0), (26, 0), (27, 0), (28, 0)] {
        if let Some(o) = pdf.document.objects.get(&id) {
            assert!(o.as_stream().is_ok_and(|s| s.content.is_empty()));
        }
    }
    // All 6 public purely-unmapped fixtures never return complete text or fake glyphs.
    for path in [
        "tests/fixtures/electron/interop/print-semitic/hebrew-reference.pdf",
        "tests/fixtures/electron/interop/print-semitic/hebrew-punctuation-reference.pdf",
        "tests/fixtures/electron/interop/print-semitic/syriac-punctuation-reference.pdf",
        "native/pdf-page-ops/tests/fixtures/semtext/arabic-reference.pdf",
        "native/pdf-page-ops/tests/fixtures/semtext/hebrew-reference.pdf",
        "native/pdf-page-ops/tests/fixtures/semtext/syriac-reference.pdf",
    ] {
        let b = read_fix(path);
        assert_eq!(op54_text(&b, json!({})), unsup, "strict {path}");
        assert_eq!(op54_text(&b, ocr.clone()), unsup, "ocr {path}");
        let (p, _) = check_partial(&b, json!({"omitUnmappedText": true}), "", &[]);
        assert_eq!(p["items"], json!([]), "{path}");
        assert_eq!(p["styles"], json!({}), "{path}");
    }
    // Fully mapped public fixture matches strict output without `hasUnmappedText`.
    let h = read_fix("native/pdf-page-ops/tests/fixtures/damaged-recovery/healthy.pdf");
    let strict = op54_text(&h, json!({}));
    let optin = op54_text(&h, json!({"omitUnmappedText": true}));
    assert_eq!(strict["kind"], "text");
    assert_eq!(optin, strict);
    assert!(optin["content"].get("hasUnmappedText").is_none());
}

#[test]
fn unmapped_glyphs_advance_without_joining_adjacent_words() {
    use serde_json::json;
    let optin = json!({"omitUnmappedText": true});
    let unsup = json!({"kind": "unsupported"});
    let fm_w: &[(i64, i64)] = &[(0x20, 300), (0x41, 600), (0x42, 600), (0x43, 0), (0x99, 0)];
    let fu_w: &[(i64, i64)] = &[(0x01, 1500), (0x02, 0)];
    // Type0 horizontal & vertical: Tc/TJ, zero-width & combining, whitespace, EOL, RTL, Identity-V.
    type Case<'a> = (&'a [u8], bool, &'a str, &'a [ExpectedCoordinate]);
    let cases: &[Case<'_>] = &[
        (b"BT /FM 10 Tf 1 Tc 1 0 0 1 72 700 Tm <0041> Tj /FU 10 Tf <0001> Tj /FM 10 Tf <0042> Tj 0 Tc 1 0 0 1 72 660 Tm [<0041> -200 <9999> -300 <0042>] TJ ET", false, "A B\nA B", &[(0, 4, 72.0, 1e-6), (1, 4, 95.0, 1e-6), (2, 4, 72.0, 1e-6), (3, 4, 89.0, 1e-6)]),
        (b"BT /FM 10 Tf 1 0 0 1 72 700 Tm <004100990042> Tj 1 0 0 1 72 660 Tm <004100990043> Tj ET", false, "A B\nA \u{0301}", &[(1, 4, 78.0, 1e-6)]),
        (b"BT /FM 10 Tf 1 0 0 1 72 700 Tm <00410020> Tj /FU 10 Tf <0001> Tj /FM 10 Tf <0042> Tj ET", false, "A B", &[]),
        (b"BT /FU 10 Tf 1 0 0 1 72 700 Tm <0001> Tj /FM 10 Tf <0041> Tj /FU 10 Tf <0001> Tj ET", false, "A", &[]),
        (b"BT /FM 12 Tf 1 0 0 1 72 700 Tm <0041> Tj /FU 12 Tf 1 0 0 1 72 650 Tm <00010002> Tj /FM 12 Tf 1 0 0 1 72 600 Tm <0042> Tj ET", false, "A\nB", &[]),
        (b"BT /FM 10 Tf 1 0 0 1 200 700 Tm <0041> Tj /FU 10 Tf 1 0 0 1 180 700 Tm <0001> Tj /FM 10 Tf 1 0 0 1 160 700 Tm <0042> Tj ET", false, "A B", &[]),
        (b"BT /FM 10 Tf 1 0 0 1 100 700 Tm <0041> Tj /FU 10 Tf <0001> Tj /FM 10 Tf <0042> Tj ET", true, "A B", &[(1, 5, 675.0, 1e-6)]),
    ];
    for &(stream, vert, want, pts) in cases {
        let mut d = Document::with_version("1.7");
        let wm = if vert { &[] } else { fm_w };
        let wu = if vert { &[] } else { fu_w };
        let fm = add_partial_type0(&mut d, wm, vert.then_some(-1000), Some(PARTIAL_AB_CMAP));
        let fu = add_partial_type0(&mut d, wu, vert.then_some(-1500), None);
        let res = dictionary! { "Font" => dictionary! { "FM" => fm, "FU" => fu } };
        let (bytes, _) = build_text_page(&mut d, res, stream, &[]);
        assert_eq!(op54_text(&bytes, json!({})), unsup);
        check_partial(&bytes, optin.clone(), want, pts);
    }
}

#[test]
fn partial_text_accounts_for_simple_and_type3_widths() {
    use serde_json::json;
    let optin = json!({"omitUnmappedText": true});
    let unsup = json!({"kind": "unsupported"});
    // Simple embedded TrueType with /Widths + Tw word spacing on code 0x20.
    let mut ds = Document::with_version("1.7");
    let ff2 = ds.add_object(Stream::new(dictionary! {}, b"dummy-ttf".to_vec()));
    let fd = ds.add_object(dictionary! { "Type" => "FontDescriptor", "FontName" => "UnmapTT", "Flags" => 4, "FontFile2" => ff2 });
    let fus = ds.add_object(dictionary! { "Type" => "Font", "Subtype" => "TrueType", "BaseFont" => "UnmapTT", "FontDescriptor" => fd, "FirstChar" => 32, "LastChar" => 33, "Widths" => vec![400.into(), 800.into()] });
    let fh = add_helv_winansi(&mut ds);
    let ress = dictionary! { "Font" => dictionary! { "FH" => fh, "FU" => fus } };
    let ss = b"BT /FH 10 Tf 5 Tw 1 0 0 1 72 700 Tm (A) Tj /FU 10 Tf ( !) Tj /FH 10 Tf (B) Tj ET";
    let (bs, _) = build_text_page(&mut ds, ress, ss, &[]);
    assert_eq!(op54_text(&bs, json!({})), unsup);
    check_partial(&bs, optin.clone(), "A B", &[(1, 4, 95.67, 1e-4)]);
    // Type3 with explicit /Widths and partial /Differences (reusing Type3TestSpec).
    let nm = |s: &[u8]| Object::Name(s.to_vec());
    let diffs = vec![65.into(), nm(b"A"), nm(b"customUnknownGlyph"), nm(b"C")];
    let mut spec = Type3TestSpec::with_to_unicode(b"BT /F1 10 Tf 72 700 Td (ABC) Tj ET", b"");
    (spec.to_unicode, spec.first_char, spec.last_char) = (None, Some(65), Some(67));
    spec.widths = Some(vec![500.into(), 700.into(), 600.into()]);
    spec.encoding = Some(dictionary! { "Type" => "Encoding", "Differences" => diffs }.into());
    let (bt3, _) = build_type3_single_page_pdf(spec);
    assert_eq!(op54_text(&bt3, json!({})), unsup);
    let (_, t3_n) = check_partial(&bt3, optin.clone(), "A C", &[(1, 4, 84.0, 1e-6)]);
    assert_eq!(t3_n, 2);
}

#[test]
fn omitted_text_separates_form_and_annotation_runs() {
    use serde_json::json;
    let optin = json!({"omitUnmappedText": true});
    let unsup = json!({"kind": "unsupported"});
    let mk_form = |d: &mut Document, f: ObjectId, s: &[u8]| {
        let res = dictionary! { "Font" => dictionary! { "F" => f } };
        let dict = dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()], "Resources" => res };
        d.add_object(Stream::new(dict, s.to_vec()))
    };
    let (mut df, fm, fu) = mixed_pair();
    let form = mk_form(&mut df, fu, b"BT /F 10 Tf 1 0 0 1 78 700 Tm <0001> Tj ET");
    let resf = dictionary! { "Font" => dictionary! { "FM" => fm }, "XObject" => dictionary! { "Fm1" => form } };
    let sf = b"BT /FM 10 Tf 1 0 0 1 72 700 Tm <0041> Tj ET /Fm1 Do BT /FM 10 Tf 1 0 0 1 78 700 Tm <0042> Tj ET";
    let (bf, _) = build_text_page(&mut df, resf, sf, &[]);
    assert_eq!(op54_text(&bf, json!({})), unsup);
    check_partial(&bf, optin, "A B", &[]);
    let (mut da, fma, fua) = mixed_pair();
    let ap_u = mk_form(&mut da, fua, b"BT /F 10 Tf 1 0 0 1 0 4 Tm <0001> Tj ET");
    let ap_m = mk_form(&mut da, fma, b"BT /F 10 Tf 1 0 0 1 0 4 Tm <0042> Tj ET");
    let an = |d: &mut Document, y: i64, ap: ObjectId| -> Object {
        d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "FreeText", "Rect" => vec![72.into(), y.into(), 172.into(), (y + 20).into()], "AP" => dictionary! { "N" => ap } }).into()
    };
    let ans = [an(&mut da, 600, ap_u), an(&mut da, 550, ap_m)];
    let resa = dictionary! { "Font" => dictionary! { "FM" => fma } };
    let (ba, _) = build_text_page(&mut da, resa, b"BT /FM 10 Tf 72 700 Td <0041> Tj ET", &ans);
    assert_eq!(op54_text(&ba, json!({"includeAnnotationText":true})), unsup);
    let ao = json!({"includeAnnotationText": true, "omitUnmappedText": true});
    check_partial(&ba, ao, "A\nB", &[]);
}

#[test]
fn actual_text_can_cover_unmapped_glyphs_but_cannot_bypass_limits() {
    use serde_json::json;
    let optin = json!({"omitUnmappedText": true});
    let unsup = json!({"kind": "unsupported"});
    // /ActualText covering unmapped font is complete; uncovered glyph marks incomplete + separates.
    let at_opts = json!({"applyActualText": true, "omitUnmappedText": true});
    let at1: &[u8] =
        b"BT /F1 12 Tf 72 700 Td /Span << /ActualText (Covered) >> BDC <0001> Tj EMC ET";
    let at2: &[u8] = b"BT /F1 12 Tf 72 700 Td /Span << /ActualText (Covered) >> BDC <0001> Tj EMC <0002> Tj /Span << /ActualText (Next) >> BDC <0003> Tj EMC ET";
    for (s, want, unm) in [(at1, "Covered", false), (at2, "Covered Next", true)] {
        let mut d = Document::with_version("1.7");
        let f1 = add_partial_type0(&mut d, &[], None, None);
        let (bytes, _) = build_single_page_with_font(f1, s, &mut d);
        let env = op54_text(&bytes, at_opts.clone());
        assert_eq!(env["kind"], "text");
        assert_eq!(joined_text(&env["content"]), want);
        let flag = env["content"].get("hasUnmappedText");
        assert_eq!(flag, unm.then_some(&json!(true)));
    }
    // Missing metrics or malformed codes still invalidate the page.
    let s_sim: &[u8] = b"BT /FOK 12 Tf 72 700 Td <0041> Tj /FBAD 12 Tf (x) Tj ET";
    let s_cid: &[u8] = b"BT /FOK 12 Tf 72 700 Td <0041> Tj /FBAD 12 Tf <0001> Tj ET";
    let s_odd: &[u8] = b"BT /FOK 12 Tf 72 700 Td <0041> Tj /FBAD 12 Tf <0001FF> Tj ET";
    let bad_cm: &[u8] = b"begincmap 1 begincodespacerange <0000> endcmap";
    for lbl in ["no_widths", "mmtype1", "bad_cmap", "odd_bytes", "bad_dw"] {
        let (mut d, f_ok, f_u) = mixed_pair();
        let stream = match lbl {
            "no_widths" | "mmtype1" => s_sim,
            "odd_bytes" => s_odd,
            _ => s_cid,
        };
        let f_bad = match lbl {
            "no_widths" => d.add_object(dictionary! { "Type" => "Font", "Subtype" => "TrueType", "BaseFont" => "UnknownNoWidthsFont", "Encoding" => "WinAnsiEncoding" }),
            "mmtype1" => d.add_object(dictionary! { "Type" => "Font", "Subtype" => "MMType1", "BaseFont" => "SomeMMFont" }),
            "bad_cmap" => add_partial_type0(&mut d, &[], None, Some(bad_cm)),
            "odd_bytes" => f_u,
            _ => {
                let csi = dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 };
                let cid = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "BadDW", "CIDSystemInfo" => csi, "DW" => Object::string_literal("not-a-number") });
                d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "BadDW", "Encoding" => "Identity-H", "DescendantFonts" => vec![cid.into()] })
            }
        };
        let res = dictionary! { "Font" => dictionary! { "FOK" => f_ok, "FBAD" => f_bad } };
        let (bytes, _) = build_text_page(&mut d, res, stream, &[]);
        assert_eq!(op54_text(&bytes, optin.clone()), unsup, "{lbl}");
    }
    // Glyph budget is enforced across unmapped glyphs; strict default remains `b"null"`.
    let (mut d, f_ok, f_u) = mixed_pair();
    let res = dictionary! { "Font" => dictionary! { "FOK" => f_ok, "FU" => f_u } };
    let s = b"BT /FOK 12 Tf 72 700 Td <0041> Tj /FU 12 Tf <000100020003> Tj ET";
    let (bytes, pid) = build_text_page(&mut d, res, s, &[]);
    let pdf = SourcePdf::open_plaintext(&bytes[..], bytes.len() as u64).unwrap();
    let opts: TextOptions = serde_json::from_value(optin).unwrap();
    let mut lim = Limits::PRODUCTION;
    lim.max_glyphs = 3;
    let r3 = read_page_text_with_limits(&pdf, pid, &opts, lim).unwrap();
    assert_eq!(r3, b"null");
    lim.max_glyphs = 4;
    let r4 = read_page_text_with_limits(&pdf, pid, &opts, lim).unwrap();
    let ok: Value = serde_json::from_slice(&r4).unwrap();
    assert_eq!(ok["hasUnmappedText"], true);
    assert_eq!(joined_text(&ok), "A");
    let def = TextOptions::default();
    assert_eq!(read_page_text(&pdf, pid, &def).unwrap(), b"null");
}

#[test]
fn embedded_type1_builtin_encoding_and_symbol_c_names_decode_math_glyphs() {
    use serde_json::json;

    // 1. Embedded Type 1 font (Computer Modern-style CMMI10 + CMSY10 + MSAM10) with no
    //    /Encoding and no /ToUnicode: built-in /Encoding in clear-text header must decode
    //    math glyphs cleanly across both PFA/raw and PFB headers via range-backed op 54.
    let mut doc = Document::with_version("1.7");
    let type1_header = b"%!PS-AdobeFont-1.0: CMMI10 003.002\n\
11 dict begin\n\
/FontType 1 def\n\
/Encoding 256 array\n\
0 1 255 {1 index exch /.notdef put} for\n\
dup 14 /delta put\n\
dup 34 /epsilon put\n\
dup 54 /lessorequalslant put\n\
dup 60 /less put\n\
dup 62 /greater put\n\
dup 106 /bar put\n\
dup 120 /x put\n\
readonly def\n\
currentdict end\n\
currentfile eexec\n\
\x80\x90\xA0\xB0";
    let ff1 = doc.add_object(Stream::new(
        dictionary! { "Length1" => type1_header.len() as i64 },
        type1_header.to_vec(),
    ));
    let fd1 = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "SXQQOU+CMMI10",
        "Flags" => 4,
        "Ascent" => 694,
        "Descent" => -194,
        "FontFile" => ff1,
    });
    let mut widths1 = vec![Object::Integer(500); 121];
    widths1[14] = 444.into(); // delta
    widths1[34] = 406.into(); // epsilon
    widths1[54] = 778.into(); // lessorequalslant
    widths1[60] = 778.into(); // less
    widths1[62] = 778.into(); // greater
    widths1[106] = 278.into(); // bar
    widths1[120] = 572.into(); // x
    let f_math = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "SXQQOU+CMMI10",
        "FirstChar" => 0,
        "LastChar" => 120,
        "Widths" => widths1,
        "FontDescriptor" => fd1,
    });

    // 2. Embedded Type 1C SymbolMT / EuclidSymbol with /Differences [2 /c45 /c61]
    let enc_sym = doc.add_object(dictionary! {
        "Type" => "Encoding",
        "Differences" => vec![2.into(), Object::Name(b"c45".to_vec()), Object::Name(b"c61".to_vec())],
    });
    let ff3 = doc.add_object(Stream::new(
        dictionary! { "Subtype" => "Type1C" },
        b"dummy-cff".to_vec(),
    ));
    let fd_sym = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "KBIFJG+EuclidSymbol",
        "Flags" => 4,
        "FontFile3" => ff3,
    });
    let f_sym = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "KBIFJG+EuclidSymbol",
        "FirstChar" => 2,
        "LastChar" => 3,
        "Widths" => vec![549.into(), 549.into()],
        "Encoding" => enc_sym,
        "FontDescriptor" => fd_sym,
    });

    let res = dictionary! { "Font" => dictionary! { "F1" => f_math, "F2" => f_sym } };
    // Draws: |x| < δ ⩽ ε − =
    let stream = b"BT /F1 10 Tf 72 700 Td <6A786A> Tj 18 0 Td <3C> Tj 10 0 Td <0E> Tj 8 0 Td <36> Tj 10 0 Td <22> Tj /F2 10 Tf 8 0 Td <0203> Tj ET";
    let (bytes, _) = build_text_page(&mut doc, res, stream, &[]);

    let resp = op54_text(
        &bytes,
        json!({ "omitUnmappedText": true, "includeCharMetrics": true }),
    );
    assert_eq!(resp["kind"], "text");
    let content = &resp["content"];
    assert!(content.get("hasUnmappedText").is_none());
    let text = joined_text(content);
    assert!(text.contains("|x|"), "missing |x| in {text:?}");
    assert!(text.contains('<'), "missing < in {text:?}");
    assert!(text.contains('\u{03B4}'), "missing delta in {text:?}");
    assert!(text.contains('\u{2A7D}'), "missing <=slant in {text:?}");
    assert!(text.contains('\u{03B5}'), "missing epsilon in {text:?}");
    assert!(
        text.contains("\u{2212}="),
        "missing minus/equals in {text:?}"
    );

    // Verify per-font charWidths emitted when includeCharMetrics: true.
    let math_style = content["styles"]
        .as_object()
        .unwrap()
        .values()
        .find(|s| s["charWidths"].get("x").is_some())
        .expect("math style should contain charWidths");
    assert_eq!(math_style["charWidths"]["x"], 572);
    assert_eq!(math_style["charWidths"]["\u{03B5}"], 406);
}

#[test]
fn include_char_metrics_emits_space_width_and_splits_nonuniform_justified_spaces() {
    use serde_json::json;

    let mut doc = Document::with_version("1.7");
    let fh = add_helv_winansi(&mut doc);
    let res = dictionary! { "Font" => dictionary! { "F1" => fh } };
    // Line 1: uniform TJ -350 spaces (3.5pt at 10pt font size) -> merged with spaceWidth == 3.5.
    // Line 2: non-uniform spaces (-200 then -500) -> split so each run keeps uniform spacing.
    let stream =
        b"BT /F1 10 Tf 72 700 Td [(One)-350(two)-350(three)] TJ 0 -20 Td [(A)-200(B)-500(C)] TJ ET";
    let (bytes, _) = build_text_page(&mut doc, res, stream, &[]);

    let plain = op54_text(&bytes, json!({}));
    assert!(plain["content"]["styles"]
        .as_object()
        .unwrap()
        .values()
        .all(|s| s.get("charWidths").is_none()));
    assert!(plain["content"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i.get("spaceWidth").is_none()));

    let with_metrics = op54_text(&bytes, json!({ "includeCharMetrics": true }));
    let items = with_metrics["content"]["items"].as_array().unwrap();
    let line1 = items
        .iter()
        .find(|i| i["str"] == "One two three")
        .expect("uniform TJ spaces should stay merged");
    assert_approx(
        line1["spaceWidth"].as_f64().unwrap(),
        3.5,
        "uniform TJ spaceWidth",
    );
    // Line 2 should NOT merge A B C with mismatched 2pt vs 5pt spaces into a single span.
    assert!(
        items.iter().all(|i| i["str"] != "A B C"),
        "non-uniform justified spaces should split into separate positioned runs: {items:?}"
    );
    assert_eq!(
        joined_text(&with_metrics["content"]),
        "One two three\nA B C"
    );
}

#[test]
fn type1_builtin_encoding_handles_unmatched_rparen_and_notdef_override() {
    use serde_json::json;

    // 1. Unmatched `)` before `/Encoding` must not stall the tokenizer, and a later
    //    `dup 65 /.notdef put` must clear the earlier `dup 65 /A put` assignment.
    let mut doc = Document::with_version("1.7");
    let header = b"%!PS-AdobeFont-1.0: MalformedParenTest\n\
11 dict begin\n\
) ) /FontType 1 def\n\
/Encoding 256 array\n\
dup 65 /A put\n\
dup 66 /B put\n\
dup 65 /.notdef put\n\
readonly def\n\
currentdict end\n\
currentfile eexec\n\
\x80\x90";
    let ff = doc.add_object(Stream::new(
        dictionary! { "Length1" => header.len() as i64 },
        header.to_vec(),
    ));
    let fd = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ABCDEF+CustomT1",
        "Flags" => 4,
        "FontFile" => ff,
    });
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+CustomT1",
        "FirstChar" => 65,
        "LastChar" => 66,
        "Widths" => vec![600.into(), 600.into()],
        "FontDescriptor" => fd,
    });
    let res = dictionary! { "Font" => dictionary! { "F1" => f1 } };
    let (bytes, _) = build_text_page(&mut doc, res, b"BT /F1 10 Tf 72 700 Td <4142> Tj ET", &[]);
    let resp = op54_text(&bytes, json!({ "omitUnmappedText": true }));
    assert_eq!(resp["kind"], "text");
    // Code 65 was overridden to `.notdef`, so only `B` (code 66) decodes and hasUnmappedText is set.
    assert_eq!(joined_text(&resp["content"]), "B");
    assert_eq!(resp["content"]["hasUnmappedText"], true);
}

#[test]
fn char_widths_omits_conflicting_advances_and_scales_whitespace_under_ctm() {
    use serde_json::json;

    // Font maps codes 1 and 2 both to 'A' via /ToUnicode, with conflicting widths (500 vs 1000),
    // and code 3 to 'B' (600).
    let mut doc = Document::with_version("1.7");
    let to_unicode = doc.add_object(Stream::new(
        dictionary! {},
        b"/CIDInit /ProcSet findresource begin\n\
12 dict begin begincmap\n\
1 begincodespacerange <01> <03> endcodespacerange\n\
3 beginbfchar\n\
<01> <0041>\n\
<02> <0041>\n\
<03> <0042>\n\
endbfchar\n\
endcmap CMapName currentdict /CMap defineresource pop end end"
            .to_vec(),
    ));
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ConflictWidthFont",
        "FirstChar" => 1,
        "LastChar" => 3,
        "Widths" => vec![500.into(), 1000.into(), 600.into()],
        "ToUnicode" => to_unicode,
    });
    let fh = add_helv_winansi(&mut doc);
    let res = dictionary! { "Font" => dictionary! { "F1" => f1, "F2" => fh } };
    // First line: conflicting A widths (500 and 1000) + B (600).
    // Second line: under `2 0 0 2 0 0 cm`, non-uniform TJ spaces (-200 then -500) at 10 Tf:
    // the split standalone space (-500 => 5pt in text space => 10pt in page space) must have width ~10.
    let stream = b"BT /F1 10 Tf 72 700 Td <010203> Tj ET\n\
q 2 0 0 2 0 0 cm BT /F2 10 Tf 36 320 Td [(A)-200(B)-500(C)] TJ ET Q";
    let (bytes, _) = build_text_page(&mut doc, res, stream, &[]);

    let resp = op54_text(&bytes, json!({ "includeCharMetrics": true }));
    assert_eq!(resp["kind"], "text");
    let styles = resp["content"]["styles"].as_object().unwrap();
    let conflict_style = styles
        .values()
        .find(|s| s["charWidths"].get("B").is_some())
        .expect("conflict font style should emit non-conflicting B width");
    assert_eq!(conflict_style["charWidths"]["B"], 600);
    assert!(
        conflict_style["charWidths"].get("A").is_none(),
        "conflicting 'A' advances must be omitted from charWidths: {conflict_style:?}"
    );

    let items = resp["content"]["items"].as_array().unwrap();
    let split_space = items
        .iter()
        .find(|i| i["str"] == " ")
        .expect("non-uniform space under 2x CTM should emit a standalone space item");
    assert_approx(
        split_space["width"].as_f64().unwrap(),
        10.0,
        "standalone space width in page units under 2x CTM",
    );
}
