//! EVB-specific viewer query dispatcher (adding `stampSize`, `sourceDpi`,
//! and compact `labelRanges` on top of `evb_pdf_reader`'s standard viewer
//! queries while preserving `ViewerEncryptionPolicy::RefuseEncrypted` on
//! `evb-pdf-page-ops.wasm`).
use super::{dpi, stamp, Reference, ViewerSourceSession};
use crate::catalog::read_page_label_ranges;
use crate::pdf_source::{collect_object_references, ByteSource, ObjectHeaders, TargetedLoader};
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
    },
}

#[cfg(test)]
pub(crate) fn read_viewer_data<S: ByteSource>(source: S, len: u64, tail: &[u8]) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    evb_read_viewer_data(&mut session, tail)
}

pub(crate) fn evb_read_viewer_data<S: ByteSource>(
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
        EvbQuery::Document => session.execute_reader_query(ReaderQuery::Document, None),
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
        } => session.execute_reader_query(
            ReaderQuery::Text {
                page_number,
                options,
            },
            None,
        ),
    }
}

/// Reads compact `/PageLabels` ranges sparsely before any dense expansion.
/// Absent `/PageLabels` or `/PageLabels null` returns `ranges: null`; an empty
/// tree returns `ranges: []`. Traversal-limit or I/O errors fail the query so
/// callers keep labels unresolved instead of conflating failure with absence.
fn viewer_label_ranges<S: ByteSource>(session: &mut ViewerSourceSession<S>) -> Result<Value> {
    session.prepare_backing(ObjectHeaders::Viewer, None)?;
    let (source, len, indexes) = session.active_backing();
    let (reader, index, object_streams) = indexes.reader(&source, len, ObjectHeaders::Viewer)?;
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
}
