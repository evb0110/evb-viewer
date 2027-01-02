//! EVB-specific viewer query dispatcher (adding `stampSize`, `sourceDpi`,
//! and compact `labelRanges` on top of `evb_pdf_reader`'s standard viewer
//! queries while preserving `ViewerEncryptionPolicy::RefuseEncrypted` on
//! `evb-pdf-page-ops.wasm`).
use super::{dpi, stamp, Reference, ViewerSourceSession};
use crate::catalog::read_page_label_ranges;
use crate::pdf_source::{collect_object_references, ByteSource, ReadPolicy, TargetedLoader};
use crate::types::{PdfObjectSource, Result};
use crate::viewer_text::TextOptions;
use evb_pdf_reader::pdf_source::viewer::data::{serialize_viewer_data_response, ReaderQuery};
use lopdf::Object;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum EvbQuery {
    Document,
    Page {
        page_number: u32,
    },
    Annotations {
        page_number: u32,
        intent: String,
        #[serde(default)]
        include_link_text: bool,
        start_index: Option<usize>,
    },
    StampSize {
        page_number: u32,
        r#ref: Reference,
    },
    SourceDpi {
        page_number: u32,
    },
    Structure {
        page_number: u32,
    },
    Labels,
    LabelRanges,
    Outline,
    Metadata,
    Destination {
        name: String,
    },
    PageIndex {
        r#ref: Reference,
    },
    Text {
        page_number: u32,
        options: TextOptions,
        #[serde(default)]
        include_glyphless_fonts: bool,
    },
}

#[cfg(test)]
pub(crate) fn read_viewer_data<S: ByteSource>(source: S, len: u64, tail: &[u8]) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    evb_read_viewer_data(&mut session, tail)
}

pub fn evb_read_viewer_data<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    tail: &[u8],
) -> Result<Vec<u8>> {
    let query: EvbQuery = crate::parse_json_sidecar_bytes(tail, "viewer query")?;
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    session.use_desktop_limits();
    match query {
        EvbQuery::StampSize {
            page_number,
            r#ref: reference,
        } => {
            let response = stamp::read_stamp_size(
                &session.source,
                session.len,
                &mut session.indexes,
                page_number,
                (reference.num, reference.gen),
            )?;
            serialize_viewer_data_response(&response)
        }
        EvbQuery::SourceDpi { page_number } => {
            let response = dpi::source_dpi(session, page_number)?;
            serialize_viewer_data_response(&response)
        }
        EvbQuery::Document => {
            let raw = session.execute_reader_query(ReaderQuery::Document, None)?;
            if document_reads_right_to_left(session) {
                let mut reply: Value = serde_json::from_slice(&raw)?;
                if let Some(obj) = reply.as_object_mut() {
                    obj.insert("rightToLeft".into(), Value::Bool(true));
                    return session.serialize_viewer_data(&reply);
                }
            }
            Ok(raw)
        }
        EvbQuery::Page { page_number } => {
            session.execute_reader_query(ReaderQuery::Page { page_number }, None)
        }
        EvbQuery::Annotations {
            page_number,
            intent,
            include_link_text,
            start_index,
        } => session.execute_reader_query(
            ReaderQuery::Annotations {
                page_number,
                intent,
                include_link_text,
                start_index,
            },
            None,
        ),
        EvbQuery::Structure { page_number } => {
            session.execute_reader_query(ReaderQuery::Structure { page_number }, None)
        }
        EvbQuery::Labels => session.execute_reader_query(ReaderQuery::Labels, None),
        EvbQuery::LabelRanges => {
            let response = viewer_label_ranges(session)?;
            session.serialize_viewer_data(&response)
        }
        EvbQuery::Outline => session.execute_reader_query(ReaderQuery::Outline, None),
        EvbQuery::Metadata => session.execute_reader_query(ReaderQuery::Metadata, None),
        EvbQuery::Destination { name } => {
            session.execute_reader_query(ReaderQuery::Destination { name }, None)
        }
        EvbQuery::PageIndex { r#ref } => {
            session.execute_reader_query(ReaderQuery::PageIndex { r#ref }, None)
        }
        EvbQuery::Text {
            page_number,
            options,
            include_glyphless_fonts,
        } => {
            let raw = session.execute_reader_query(
                ReaderQuery::Text {
                    page_number,
                    options,
                },
                None,
            )?;
            if include_glyphless_fonts {
                identify_glyphless_fonts(session, raw)
            } else {
                Ok(raw)
            }
        }
    }
}

/// A painted monospace can have the same ascent, descent and 500-unit advances
/// as an OCR font. Identify the tiny glyphless program itself, without reading
/// arbitrary font programs or making a failed optional lookup hide page text.
fn identify_glyphless_fonts<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    raw: Vec<u8>,
) -> Result<Vec<u8>> {
    if !std::str::from_utf8(&raw).is_ok_and(|s| s.contains("\"monospace\"")) {
        return Ok(raw);
    }
    let mut reply: Value = serde_json::from_slice(&raw)?;
    let Some(styles) = reply
        .pointer_mut("/content/styles")
        .and_then(Value::as_object_mut)
    else {
        return Ok(raw);
    };
    let mut found = false;
    let (source, len, indexes) = session.active_backing();
    let Ok((reader, index, streams)) = indexes.reader(&source, len, ReadPolicy::Display) else {
        return Ok(raw);
    };
    let mut target = TargetedLoader::sharing_object_streams(&reader, index, streams);
    for (name, style) in styles {
        if style["fontFamily"] != "monospace"
            || style["ascent"] != 1.0
            || style["descent"] != -0.001
        {
            continue;
        }
        let Some((n, g)) = name.strip_prefix("f_").and_then(|s| s.split_once('_')) else {
            continue;
        };
        let (Ok(n), Ok(g)) = (n.parse(), g.parse()) else {
            continue;
        };
        if glyphless_program(&source, &mut target, (n, g)) == Some(true) {
            style["glyphlessFont"] = Value::Bool(true);
            found = true;
        }
    }
    if found {
        let marked = session.serialize_viewer_data(&reply)?;
        // Preserve a valid page whose added hint would exceed the reply limit.
        if marked != br#"{"kind":"unsupported"}"# {
            return Ok(marked);
        }
    }
    Ok(raw)
}

fn glyphless_program<S: ByteSource + ?Sized>(
    source: &S,
    target: &mut TargetedLoader<'_, '_, S>,
    id: lopdf::ObjectId,
) -> Option<bool> {
    use std::io::Read;
    const FONT: &[u8] = include_bytes!("../tesseract/pdf.ttf");
    // Some Tesseract builds store the same program with a closing NUL.
    let is_font = |program: &[u8]| {
        program
            .strip_prefix(FONT)
            .is_some_and(|rest| rest.len() < 4 && rest.iter().all(|byte| *byte == 0))
    };
    let font = target.ensure_resolved_object(Object::Reference(id)).ok()?;
    let font = font.as_dict().ok()?;
    if font.get(b"BaseFont").and_then(Object::as_name).ok()? != b"GlyphLessFont"
        || font.get(b"Subtype").and_then(Object::as_name).ok()? != b"Type0"
    {
        return None;
    }
    let descendants = target
        .ensure_resolved_object(font.get(b"DescendantFonts").ok()?.clone())
        .ok()?;
    let child = target
        .ensure_resolved_object(descendants.as_array().ok()?.first()?.clone())
        .ok()?;
    let descriptor = target
        .ensure_resolved_object(child.as_dict().ok()?.get(b"FontDescriptor").ok()?.clone())
        .ok()?;
    let file = descriptor
        .as_dict()
        .ok()?
        .get(b"FontFile2")
        .ok()?
        .as_reference()
        .ok()?;
    target.ensure_object(file).ok()?;
    let dict = &target
        .document
        .get_object(file)
        .ok()?
        .as_stream()
        .ok()?
        .dict;
    let (offset, len) = target.stream_range(file)?;
    if len > 2 * FONT.len() as u64 {
        return None;
    }
    let mut bytes = vec![0; len as usize];
    source.read_at(offset, &mut bytes).ok()?;
    if let Ok(filter) = dict.get(b"Filter") {
        if filter.as_name().ok()? != b"FlateDecode" {
            return None;
        }
        let mut decoded = Vec::new();
        flate2::read::ZlibDecoder::new(&bytes[..])
            .take(FONT.len() as u64 + 4)
            .read_to_end(&mut decoded)
            .ok()?;
        return Some(is_font(&decoded));
    }
    Some(is_font(&bytes))
}

fn document_reads_right_to_left<S: ByteSource>(session: &mut ViewerSourceSession<S>) -> bool {
    let (source, len, indexes) = session.active_backing();
    let Ok((reader, index, streams)) = indexes.reader(&source, len, ReadPolicy::Display) else {
        return false;
    };
    let mut target = TargetedLoader::sharing_object_streams(&reader, index, streams);
    if target.viewer_root().is_err() || super::super::load_reading_direction(&mut target).is_err() {
        return false;
    }
    crate::conformance::catalog_reads_right_to_left(&target.document)
}

/// Reads compact `/PageLabels` ranges sparsely before any dense expansion.
/// Absent `/PageLabels` or `/PageLabels null` returns `ranges: null`; an empty
/// tree returns `ranges: []`. Traversal-limit or I/O errors fail the query so
/// callers keep labels unresolved instead of conflating failure with absence.
fn viewer_label_ranges<S: ByteSource>(session: &mut ViewerSourceSession<S>) -> Result<Value> {
    session.prepare_backing(ReadPolicy::Display, None)?;
    let (source, len, indexes) = session.active_backing();
    let (reader, index, object_streams) = indexes.reader(&source, len, ReadPolicy::Display)?;
    let mut target = TargetedLoader::sharing_object_streams(&reader, index, object_streams);
    let (_root, count) = target.viewer_root()?;
    let Ok(labels) = target.document.catalog()?.get(b"PageLabels").cloned() else {
        return Ok(json!({ "kind": "labelRanges", "ranges": null }));
    };
    let mut references = Vec::new();
    collect_object_references(&labels, &mut references);
    target.load_subgraph_stopping_at_pages(references)?;
    if matches!(target.document.resolved(&labels), Ok(Object::Null)) {
        return Ok(json!({ "kind": "labelRanges", "ranges": null }));
    }
    let ranges = read_page_label_ranges(&target.document, &labels, count)?;
    Ok(json!({ "kind": "labelRanges", "ranges": ranges }))
}

#[cfg(test)]
mod tests {
    use super::read_viewer_data;
    use crate::pdf_source::ByteSource;
    use lopdf::{dictionary, Document, Object, ObjectId, Stream};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::io::{self, Write};

    struct CountingSource<'a> {
        bytes: &'a [u8],
        reads: RefCell<Vec<(u64, u64)>>,
    }

    impl<'a> CountingSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: RefCell::new(Vec::new()),
            }
        }

        fn total_bytes_read(&self) -> u64 {
            self.reads.borrow().iter().map(|(_, len)| *len).sum()
        }
    }

    impl ByteSource for CountingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, buffer.len() as u64));
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, len));
            self.bytes.copy_range(offset, len, output)
        }
    }

    fn build_sparse_pdf(
        page_count: i64,
        page_labels: Option<Object>,
        add_unrelated_padding_and_outlines: bool,
    ) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => page_count,
                "Kids" => vec![page_id.into()],
            }),
        );
        let mut catalog = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        };
        if add_unrelated_padding_and_outlines {
            let outline_item = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Unrelated Outline"),
            });
            let outlines = doc.add_object(dictionary! {
                "Type" => "Outlines",
                "First" => outline_item,
                "Last" => outline_item,
                "Count" => 1,
            });
            catalog.set("Outlines", outlines);
            // Large unreferenced stream in the middle so a full-file read is obvious.
            let _padding = doc.add_object(Stream::new(dictionary! {}, vec![b'X'; 512 * 1024]));
        }
        if let Some(labels) = page_labels {
            catalog.set("PageLabels", labels);
        }
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("save sparse test pdf");
        bytes
    }

    fn query_json(bytes: &[u8], query: &str) -> Value {
        let raw = read_viewer_data(bytes, bytes.len() as u64, query.as_bytes())
            .expect("viewer data query should succeed");
        serde_json::from_slice(&raw).expect("valid viewer data json")
    }

    #[test]
    fn label_ranges_reads_100000_and_100001_sparse_pages_compactly_without_full_read() {
        for page_count in [100_000_i64, 100_001_i64] {
            let last_index = page_count - 1;
            let labels = dictionary! {
                "Nums" => vec![
                    0.into(),
                    dictionary! { "S" => "r" }.into(),
                    last_index.into(),
                    dictionary! {
                        "S" => "D",
                        "P" => Object::string_literal("Appendix "),
                        "St" => 1,
                    }
                    .into(),
                ],
            };
            let bytes = build_sparse_pdf(page_count, Some(labels.into()), true);
            let source = CountingSource::new(&bytes);
            let raw = read_viewer_data(&source, bytes.len() as u64, br#"{"kind":"labelRanges"}"#)
                .expect("compact labelRanges should succeed on sparse 100k+ pages");
            assert!(
                raw.len() < 512,
                "compact response should stay tiny, got {} bytes",
                raw.len()
            );
            assert!(
                source.total_bytes_read() < bytes.len() as u64 / 2,
                "compact labelRanges must not read the whole file ({} read vs {} total)",
                source.total_bytes_read(),
                bytes.len()
            );
            let parsed: Value = serde_json::from_slice(&raw).expect("valid json");
            assert_eq!(
                parsed,
                serde_json::json!({
                    "kind": "labelRanges",
                    "ranges": [
                        { "pageIndex": 0, "style": "r" },
                        { "pageIndex": last_index, "style": "D", "prefix": "Appendix ", "start": 1 }
                    ]
                })
            );
        }
    }

    #[test]
    fn label_ranges_distinguishes_absent_null_empty_literals_late_range_and_max_start() {
        // Absent /PageLabels -> ranges: null
        let absent = build_sparse_pdf(3, None, false);
        assert_eq!(
            query_json(&absent, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({ "kind": "labelRanges", "ranges": null })
        );

        // /PageLabels null -> ranges: null
        let null_labels = build_sparse_pdf(3, Some(Object::Null), false);
        assert_eq!(
            query_json(&null_labels, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({ "kind": "labelRanges", "ranges": null })
        );

        // Empty /PageLabels tree -> ranges: []
        let empty = build_sparse_pdf(
            3,
            Some(dictionary! { "Nums" => Vec::<Object>::new() }.into()),
            false,
        );
        assert_eq!(
            query_json(&empty, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({ "kind": "labelRanges", "ranges": [] })
        );

        // Authored literal "i" and "ii" preserve literal (style omitted), not Roman.
        let literals = build_sparse_pdf(
            2,
            Some(
                dictionary! {
                    "Nums" => vec![
                        0.into(),
                        dictionary! { "P" => Object::string_literal("i") }.into(),
                        1.into(),
                        dictionary! { "P" => Object::string_literal("ii") }.into(),
                    ],
                }
                .into(),
            ),
            false,
        );
        assert_eq!(
            query_json(&literals, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({
                "kind": "labelRanges",
                "ranges": [
                    { "pageIndex": 0, "prefix": "i" },
                    { "pageIndex": 1, "prefix": "ii" }
                ]
            })
        );

        // Explicit empty literal at page 0 vs late first range at page 2 + max u32 start + Unicode.
        let mut utf16_prefix = vec![0xFE, 0xFF];
        for unit in "Раздел-".encode_utf16() {
            utf16_prefix.extend_from_slice(&unit.to_be_bytes());
        }
        let mixed = build_sparse_pdf(
            4,
            Some(
                dictionary! {
                    "Nums" => vec![
                        0.into(),
                        dictionary! {}.into(),
                        2.into(),
                        dictionary! {
                            "S" => "D",
                            "P" => Object::String(utf16_prefix, lopdf::StringFormat::Literal),
                            "St" => i64::from(u32::MAX),
                        }
                        .into(),
                    ],
                }
                .into(),
            ),
            false,
        );
        assert_eq!(
            query_json(&mixed, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({
                "kind": "labelRanges",
                "ranges": [
                    { "pageIndex": 0 },
                    { "pageIndex": 2, "style": "D", "prefix": "Раздел-", "start": u32::MAX }
                ]
            })
        );

        // Late first range: compact query omits page 0 so JS normalizes to decimal 1, 2;
        // dense query still emits leading blanks for compatibility.
        let late = build_sparse_pdf(
            4,
            Some(
                dictionary! {
                    "Nums" => vec![
                        2.into(),
                        dictionary! { "S" => "r" }.into(),
                    ],
                }
                .into(),
            ),
            false,
        );
        assert_eq!(
            query_json(&late, r#"{"kind":"labelRanges"}"#),
            serde_json::json!({
                "kind": "labelRanges",
                "ranges": [
                    { "pageIndex": 2, "style": "r" }
                ]
            })
        );
        assert_eq!(
            query_json(&late, r#"{"kind":"labels"}"#),
            serde_json::json!({
                "kind": "labels",
                "labels": ["", "", "i", "ii"]
            })
        );
    }

    #[test]
    fn label_ranges_errors_on_excessive_tree_depth_instead_of_returning_absent() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => vec![page_id.into()],
            }),
        );
        let mut node: ObjectId = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), dictionary! { "S" => "r" }.into()],
        });
        for _ in 0..260 {
            node = doc.add_object(dictionary! {
                "Kids" => vec![Object::Reference(node)],
            });
        }
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "PageLabels" => Object::Reference(node),
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("save deep label tree pdf");

        let err = read_viewer_data(
            bytes.as_slice(),
            bytes.len() as u64,
            br#"{"kind":"labelRanges"}"#,
        )
        .expect_err("deep PageLabels tree must fail instead of returning absent");
        assert!(
            err.to_string().contains("depth limit"),
            "unexpected error: {err}"
        );
    }

    fn change_font_program(doc: &mut Document, font: ObjectId, change: impl FnOnce(&mut Vec<u8>)) {
        let next = |doc: &Document, id: ObjectId, key: &[u8]| {
            let value = doc.get_dictionary(id).unwrap().get(key).unwrap();
            let value = value.as_array().map_or(value, |list| &list[0]);
            value.as_reference().unwrap()
        };
        let child = next(doc, font, b"DescendantFonts");
        let descriptor = next(doc, child, b"FontDescriptor");
        let file = next(doc, descriptor, b"FontFile2");
        let file = doc.get_object_mut(file).unwrap().as_stream_mut().unwrap();
        let mut program = file.content.clone();
        change(&mut program);
        file.set_content(program);
    }

    #[test]
    fn only_the_embedded_glyphless_program_opts_into_ocr_geometry() {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let known = crate::ocr_layer::add_tesseract_font(&mut doc);
        let other = crate::ocr_layer::add_tesseract_font(&mut doc);
        let padded = crate::ocr_layer::add_tesseract_font(&mut doc);
        // Same BaseFont, advances and descriptor. Change only the font program.
        change_font_program(&mut doc, other, |program| program[0] ^= 1);
        // Some Tesseract builds close the same program with a NUL.
        change_font_program(&mut doc, padded, |program| program.push(0));
        let show = doc.add_object(Stream::new(
            dictionary! {},
            b"BT 3 Tr /OCR 20 Tf 10 80 Td <0067> Tj ET BT /Other 20 Tf 40 80 Td <0079> Tj ET BT /Padded 20 Tf 70 80 Td <0070> Tj ET"
                .to_vec(),
        ));
        let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),200.into(),100.into()],
            "Resources"=>dictionary!{"Font"=>dictionary!{"OCR"=>known,"Other"=>other,"Padded"=>padded}},"Contents"=>show});
        doc.objects.insert(
            pages,
            dictionary! {"Type"=>"Pages","Count"=>1,"Kids"=>vec![page.into()]}.into(),
        );
        let root = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        doc.trailer.set("Root", root);
        let mut data = Vec::new();
        doc.save_to(&mut data).unwrap();
        let query = |opt_in| {
            let query = serde_json::json!({"kind":"text","pageNumber":1,"options":{"includeCharMetrics":true},"includeGlyphlessFonts":opt_in});
            let response =
                read_viewer_data(&data[..], data.len() as u64, query.to_string().as_bytes())
                    .unwrap();
            serde_json::from_slice::<Value>(&response).unwrap()
        };
        let plain = query(false);
        let mut witnessed = query(true);
        let styles = witnessed["content"]["styles"].as_object_mut().unwrap();
        assert_eq!(
            styles[&format!("f_{}_{}", other.0, other.1)].get("glyphlessFont"),
            None
        );
        for font in [known, padded] {
            assert_eq!(
                styles
                    .get_mut(&format!("f_{}_{}", font.0, font.1))
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("glyphlessFont"),
                Some(Value::Bool(true))
            );
        }
        assert_eq!(
            plain, witnessed,
            "identification must not change the text or any other style metric"
        );
    }

    #[test]
    fn document_query_reports_right_to_left_only_for_r2l_viewer_preference() {
        let build = |direction: Option<&str>| {
            let mut doc = Document::with_version("1.7");
            let pages = doc.new_object_id();
            let page = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            doc.objects.insert(
                pages,
                dictionary! {"Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()]}.into(),
            );
            let mut catalog = dictionary! {"Type" => "Catalog", "Pages" => pages};
            if let Some(dir) = direction {
                let prefs = doc
                    .add_object(dictionary! {"Direction" => Object::Name(dir.as_bytes().to_vec())});
                catalog.set("ViewerPreferences", prefs);
            }
            let root = doc.add_object(catalog);
            doc.trailer.set("Root", root);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).expect("save reading direction pdf");
            bytes
        };

        let r2l = query_json(&build(Some("R2L")), r#"{"kind":"document"}"#);
        assert_eq!(r2l.get("rightToLeft"), Some(&Value::Bool(true)));

        let l2r = query_json(&build(Some("L2R")), r#"{"kind":"document"}"#);
        assert_eq!(l2r.get("rightToLeft"), None);

        let default = query_json(&build(None), r#"{"kind":"document"}"#);
        assert_eq!(default.get("rightToLeft"), None);
    }
}
