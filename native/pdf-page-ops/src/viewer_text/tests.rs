use super::*;
use crate::SourcePdf;
use lopdf::{dictionary, Document, Object, ObjectId, Stream, StringFormat};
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
        }
    );

    let full: TextOptions = serde_json::from_str(
        r#"{
            "includeMarkedContent": true,
            "disableNormalization": true,
            "textBox": "media",
            "applyActualText": true,
            "includeAnnotationText": true
        }"#,
    )
    .unwrap();
    assert!(full.include_marked_content);
    assert!(full.disable_normalization);
    assert_eq!(full.text_box, TextBox::Media);
    assert!(full.apply_actual_text);
    assert!(full.include_annotation_text);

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
        crate::load_viewer_page_source(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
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
// 3. Explicit `includeAnnotationText` Decline Semantics
// ---------------------------------------------------------------------------

#[test]
fn include_annotation_text_declines_only_when_page_has_annotations() {
    let annot = Object::Dictionary(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![72.into(), 600.into(), 200.into(), 650.into()],
        "Contents" => Object::string_literal("Note"),
    });
    let (bytes_with_annot, page_with_annot) =
        build_annot_test_pdf(Some(Object::Array(vec![annot])), Some("en-US"));

    // includeAnnotationText=true -> declines with b"null"
    let opts_with_annot = TextOptions {
        include_annotation_text: true,
        ..TextOptions::default()
    };
    let declined = open_and_read(&bytes_with_annot, page_with_annot, &opts_with_annot);
    assert_eq!(declined, b"null");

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
    let (sparse_pdf, sparse_page_id) =
        crate::load_viewer_page_source(sparse_bytes.as_slice(), sparse_bytes.len() as u64, 1)
            .unwrap();
    assert_eq!(
        read_page_text(&sparse_pdf, sparse_page_id, &opts_with_annot).unwrap(),
        b"null"
    );
}

// ---------------------------------------------------------------------------
// 4. Encodings, AGL Differences (incl. Cyrillic/Hebrew), & ToUnicode CMap
// ---------------------------------------------------------------------------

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

    // Raw (disableNormalization=true): keeps \u{FB01} intact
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
        "\u{FB01}ffi\u{03B1}\u{0410}\u{20AC}fl ok"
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
    // Type0 Identity-V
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
            Err(Decline::UnsupportedVerticalFont)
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

    // Malformed CMaps (usecmap, unclosed, overflow, reversed)
    let bad_cmaps: &[&[u8]] = &[
        b"begincmap /Other usecmap endcmap",
        b"begincmap 1 begincidchar <0001> 1 endcidchar endcmap",
        b"begincmap 1 beginbfchar <0001> <0041>",
        b"begincmap 1 beginbfrange <0010> <0005> <0041> endbfrange endcmap",
        b"begincmap 1 beginbfrange <0000> <0010> <FFF8> endbfrange endcmap",
    ];
    for bad in bad_cmaps {
        assert_eq!(
            cmap::parse_to_unicode_cmap(bad, 2).unwrap_err(),
            Decline::MalformedToUnicodeCMap
        );
    }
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
