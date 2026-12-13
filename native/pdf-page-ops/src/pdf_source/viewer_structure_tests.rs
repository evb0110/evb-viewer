use super::MAX_STRUCT_DEPTH;
use crate::pdf_source::viewer::ViewerSourceSession;
use crate::pdf_source::ByteSource;
use crate::types::Result;
use crate::viewer_text::MAX_OUTPUT_JSON_BYTES;
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{Document, Object, ObjectId};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn read_structure<S: ByteSource>(source: S, len: u64, page_number: u32) -> Result<Value> {
    let mut session = ViewerSourceSession::request(source, len)?;
    super::read_structure(&session.source, len, &mut session.indexes, page_number)
}
use lopdf::{dictionary, Stream};
use std::cell::RefCell;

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

fn fixture_path(rel: &str) -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest_dir.ancestors() {
        let candidate = ancestor.join("tests/fixtures").join(rel);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("fixture not found relative to {manifest_dir:?}: {rel}");
}

fn read_fixture_structure(rel: &str, page_number: u32) -> Result<Value> {
    let bytes = std::fs::read(fixture_path(rel))?;
    read_structure(bytes.as_slice(), bytes.len() as u64, page_number)
}

fn save_doc(doc: &mut Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic pdf");
    out
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> (u64, u64) {
    let pos = haystack
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("needle not found in PDF bytes");
    (pos as u64, (pos + needle.len()) as u64)
}

#[test]
fn reads_real_repo_tagged_fixtures_matching_pdfjs() {
    // 1. tagged-prose-table.pdf: Table -> 12 TR -> 24 TD with p5R_mc0..p5R_mc23
    let val = read_fixture_structure("pdf-text/tagged-prose-table.pdf", 1).unwrap();
    assert_eq!(val["kind"], "structure");
    let tree = &val["tree"];
    assert_eq!(tree["role"], "Root");
    let table = &tree["children"][0];
    assert_eq!(table["role"], "Table");
    let rows = table["children"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    for (row_idx, row) in rows.iter().enumerate() {
        assert_eq!(row["role"], "TR");
        let cells = row["children"].as_array().unwrap();
        assert_eq!(cells.len(), 2);
        for (col_idx, cell) in cells.iter().enumerate() {
            assert_eq!(cell["role"], "TD");
            let mcid = row_idx * 2 + col_idx;
            assert_eq!(
                cell["children"],
                json!([{ "type": "content", "id": format!("p5R_mc{mcid}") }])
            );
        }
    }

    // 2. tagged.pdf: 2-page PDF with page-specific Alt text and MCIDs
    let p1 = read_fixture_structure("electron/pdf-preservation/tagged.pdf", 1).unwrap();
    assert_eq!(
        p1,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "alt": "ORIGINAL-1",
                    "children": [{ "type": "content", "id": "p5R_mc0" }]
                }]
            }
        })
    );
    let p2 = read_fixture_structure("electron/pdf-preservation/tagged.pdf", 2).unwrap();
    assert_eq!(
        p2,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "alt": "ORIGINAL-2",
                    "children": [{ "type": "content", "id": "p8R_mc0" }]
                }]
            }
        })
    );

    // 3. tagged-insert.pdf
    let inserted =
        read_fixture_structure("electron/pdf-preservation/tagged-insert.pdf", 1).unwrap();
    assert_eq!(
        inserted,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "alt": "INSERTED-1",
                    "children": [{ "type": "content", "id": "p5R_mc0" }]
                }]
            }
        })
    );

    // 4. layers-and-tags.pdf: Figure with Alt, Catalog /Lang not duplicated on Root
    let layers =
        read_fixture_structure("electron/pdf-preservation/layers-and-tags.pdf", 1).unwrap();
    assert_eq!(
        layers,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "Figure",
                    "alt": "A scanned diagram",
                    "children": [{ "type": "content", "id": "p3R_mc0" }]
                }]
            }
        })
    );
}

#[test]
fn untagged_and_encrypted_real_fixtures() {
    let untagged = read_fixture_structure("electron/generated-text.pdf", 1).unwrap();
    assert_eq!(untagged, json!({ "kind": "structure", "tree": null }));

    let encrypted_err = read_fixture_structure("pdf-raster/encrypted.pdf", 1).unwrap_err();
    let native_err = encrypted_err
        .downcast_ref::<NativeError>()
        .expect("encrypted should return NativeError");
    assert_eq!(native_err.code, NativeErrorCode::Encrypted);
}

#[test]
fn synthetic_roles_lang_table_aria_bbox_and_objr_links() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let link_annot_a = doc.new_object_id();
    let link_annot_b = doc.new_object_id();
    let xobj_ref = doc.new_object_id();
    let indirect_objr_id = doc.new_object_id();
    let root_id = doc.new_object_id();
    let doc_elem = doc.new_object_id();
    let heading_elem = doc.new_object_id();
    let fig_elem = doc.new_object_id();
    let fig_size_elem = doc.new_object_id();
    let table_elem = doc.new_object_id();
    let tr_elem = doc.new_object_id();
    let th_elem = doc.new_object_id();
    let td_elem = doc.new_object_id();
    let link_elem = doc.new_object_id();
    let span_elem = doc.new_object_id();
    let p_elem = doc.new_object_id();
    let ns_custom = doc.new_object_id();
    let ns_pdf2 = doc.new_object_id();

    doc.objects.insert(
        link_annot_a,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 195.into(), 140.into(), 215.into()],
            "StructParent" => 1,
        }),
    );
    doc.objects.insert(
        link_annot_b,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![50.into(), 170.into(), 140.into(), 190.into()],
            "StructParent" => 2,
        }),
    );
    doc.objects.insert(
        xobj_ref,
        Object::Stream(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            b"BT ET".to_vec(),
        )),
    );
    doc.objects.insert(
        indirect_objr_id,
        Object::Dictionary(dictionary! {
            "Type" => "OBJR",
            "Pg" => page_id,
            "Obj" => link_annot_b,
        }),
    );

    // Namespaces: custom namespace maps /VendorHead -> [/H2, ns_pdf2]
    doc.objects.insert(
        ns_pdf2,
        Object::Dictionary(dictionary! {
            "Type" => "Namespace",
            "NS" => Object::string_literal("http://iso.org/pdf2/ssn"),
        }),
    );
    doc.objects.insert(
        ns_custom,
        Object::Dictionary(dictionary! {
            "Type" => "Namespace",
            "NS" => Object::string_literal("https://example.invalid/ns"),
            "RoleMapNS" => dictionary! {
                "VendorHead" => vec![Object::Name(b"H2".to_vec()), Object::Reference(ns_pdf2)],
            },
        }),
    );

    // Transitive RoleMap: /SubHeading -> /HeadingAlias -> /H3
    let role_map = dictionary! {
        "HeadingAlias" => "H3",
        "SubHeading" => "HeadingAlias",
    };

    // ClassMap overridden by /A
    let class_map = dictionary! {
        "CellDefaults" => dictionary! {
            "O" => "Table",
            "RowSpan" => 4,
            "ColSpan" => 2,
            "Scope" => "Row",
        },
        "TableSummaryClass" => dictionary! {
            "O" => "Table",
            "Summary" => Object::string_literal("Class summary"),
        },
    };

    doc.objects.insert(
        heading_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "VendorHead",
            "NS" => ns_custom,
            "Lang" => Object::string_literal("fr-CA"),
            "Pg" => page_id,
            "P" => doc_elem,
            "K" => 0,
        }),
    );
    doc.objects.insert(
        fig_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Figure",
            "Alt" => Object::string_literal("Architecture chart"),
            "Lang" => Object::string_literal("en"),
            "A" => dictionary! {
                "O" => "Layout",
                "BBox" => vec![350.into(), 900.into(), 50.into(), 700.into()],
                "Width" => 10,
                "Height" => 10,
            },
            "Pg" => page_id,
            "P" => doc_elem,
            "K" => 1,
        }),
    );
    doc.objects.insert(
        fig_size_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Figure",
            "ActualText" => Object::string_literal("Sized formula"),
            "A" => dictionary! {
                "O" => "Layout",
                "Width" => 120.5_f32,
                "Height" => 40.25_f32,
            },
            "Pg" => page_id,
            "P" => doc_elem,
            "K" => 2,
        }),
    );
    doc.objects.insert(
        th_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "TH",
            "ID" => Object::string_literal("hdr_col_1"),
            "C" => vec![Object::Name(b"CellDefaults".to_vec()), Object::Integer(0)],
            "A" => vec![
                Object::Dictionary(dictionary! {
                    "O" => "Table",
                    "Scope" => "Column",
                    "Short" => Object::string_literal("Q1"),
                    "RowSpan" => 1,
                }),
                Object::Integer(0),
            ],
            "Pg" => page_id,
            "P" => tr_elem,
            "K" => 3,
        }),
    );
    doc.objects.insert(
        td_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "TD",
            "A" => dictionary! {
                "O" => "Table",
                "RowSpan" => 2,
                "ColSpan" => 3,
                "Headers" => vec![Object::string_literal("hdr_col_1")],
            },
            "Pg" => page_id,
            "P" => tr_elem,
            "K" => 4,
        }),
    );
    doc.objects.insert(
        tr_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "TR",
            "P" => table_elem,
            "K" => vec![th_elem.into(), td_elem.into()],
        }),
    );
    doc.objects.insert(
        table_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Table",
            "C" => "TableSummaryClass",
            "A" => dictionary! {
                "O" => "Table",
                "Summary" => Object::string_literal("Quarterly numbers"),
            },
            "P" => doc_elem,
            "K" => vec![tr_elem.into()],
        }),
    );
    doc.objects.insert(
        link_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Link",
            "Alt" => Object::string_literal("Open docs"),
            "Pg" => page_id,
            "P" => doc_elem,
            "K" => vec![
                Object::Integer(5),
                Object::Dictionary(dictionary! {
                    "Type" => "OBJR",
                    "Obj" => link_annot_a,
                }),
                indirect_objr_id.into(),
                Object::Dictionary(dictionary! {
                    "Type" => "OBJR",
                    "Obj" => xobj_ref,
                }),
            ],
        }),
    );
    doc.objects.insert(
        span_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "SubHeading",
            "Pg" => page_id,
            "P" => p_elem,
            "K" => 7,
        }),
    );
    doc.objects.insert(
        p_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "Pg" => page_id,
            "P" => doc_elem,
            "K" => vec![
                Object::Integer(8),
                span_elem.into(),
                Object::Dictionary(dictionary! {
                    "Type" => "MCR",
                    "Pg" => page_id,
                    "MCID" => 6,
                }),
            ],
        }),
    );
    doc.objects.insert(
        doc_elem,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Document",
            "P" => root_id,
            "K" => vec![
                heading_elem.into(),
                fig_elem.into(),
                fig_size_elem.into(),
                table_elem.into(),
                link_elem.into(),
                p_elem.into(),
            ],
        }),
    );

    let parent_tree_id = doc.add_object(dictionary! {
        "Nums" => vec![
            0.into(),
            Object::Array(vec![
                heading_elem.into(), // mcid 0
                fig_elem.into(),     // mcid 1
                fig_size_elem.into(),// mcid 2
                th_elem.into(),      // mcid 3
                td_elem.into(),      // mcid 4
                link_elem.into(),    // mcid 5
                p_elem.into(),       // mcid 6
                span_elem.into(),    // mcid 7
                p_elem.into(),       // mcid 8
            ]),
            1.into(),
            link_elem.into(),
            2.into(),
            link_elem.into(),
        ],
    });
    doc.objects.insert(
        root_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![doc_elem.into()],
            "ParentTree" => parent_tree_id,
            "RoleMap" => role_map,
            "ClassMap" => class_map,
        }),
    );

    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "StructParents" => 0,
            "Annots" => vec![link_annot_a.into(), link_annot_b.into()],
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
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "StructTreeRoot" => root_id,
    });
    doc.trailer.set("Root", catalog_id);

    let bytes = save_doc(&mut doc);
    let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
    assert_eq!(val["kind"], "structure");

    let p_prefix = format!("p{}R", page_id.0);
    let a_id = format!("pdfjs_internal_id_{}R", link_annot_a.0);
    let b_id = format!("pdfjs_internal_id_{}R", link_annot_b.0);
    let x_id = format!("{}R", xobj_ref.0);

    let doc_node = &val["tree"]["children"][0];
    assert_eq!(doc_node["role"], "Document");
    let kids = doc_node["children"].as_array().unwrap();
    assert_eq!(kids.len(), 6);

    // Heading mapped via PDF 2.0 /NS RoleMapNS with /Lang
    assert_eq!(
        kids[0],
        json!({
            "role": "H2",
            "lang": "fr-CA",
            "children": [{ "type": "content", "id": format!("{p_prefix}_mc0") }]
        })
    );

    // Figure with normalized BBox overriding Width/Height
    assert_eq!(
        kids[1],
        json!({
            "role": "Figure",
            "alt": "Architecture chart",
            "lang": "en",
            "bbox": [50.0, 700.0, 350.0, 900.0],
            "children": [{ "type": "content", "id": format!("{p_prefix}_mc1") }]
        })
    );

    // Figure with ActualText fallback + Width/Height bbox fallback
    assert_eq!(
        kids[2],
        json!({
            "role": "Figure",
            "alt": "Sized formula",
            "bbox": [0.0, 0.0, 120.5, 40.25],
            "children": [{ "type": "content", "id": format!("{p_prefix}_mc2") }]
        })
    );

    // Table with ClassMap overridden by /A (RowSpan=1 cleared class RowSpan=4, ColSpan=2 inherited)
    assert_eq!(
        kids[3],
        json!({
            "role": "Table",
            "summary": "Quarterly numbers",
            "children": [{
                "role": "TR",
                "children": [
                    {
                        "role": "TH",
                        "structId": "hdr_col_1",
                        "colSpan": 2,
                        "scope": "Column",
                        "short": "Q1",
                        "children": [{ "type": "content", "id": format!("{p_prefix}_mc3") }]
                    },
                    {
                        "role": "TD",
                        "rowSpan": 2,
                        "colSpan": 3,
                        "headers": ["hdr_col_1"],
                        "children": [{ "type": "content", "id": format!("{p_prefix}_mc4") }]
                    }
                ]
            }]
        })
    );

    // Link with MCID, inline OBJR, indirect OBJR, and non-annotation XObject OBJR
    assert_eq!(
        kids[4],
        json!({
            "role": "Link",
            "alt": "Open docs",
            "children": [
                { "type": "content", "id": format!("{p_prefix}_mc5") },
                { "type": "annotation", "id": a_id },
                { "type": "annotation", "id": b_id },
                { "type": "object", "id": x_id },
            ]
        })
    );

    // Interleaved order: mc8, H3(transitive RoleMap)(mc7), mc6
    assert_eq!(
        kids[5],
        json!({
            "role": "P",
            "children": [
                { "type": "content", "id": format!("{p_prefix}_mc8") },
                {
                    "role": "H3",
                    "children": [{ "type": "content", "id": format!("{p_prefix}_mc7") }]
                },
                { "type": "content", "id": format!("{p_prefix}_mc6") },
            ]
        })
    );
}

#[test]
fn compact_id_prefix_handles_nonzero_generation_for_pages_and_annotations() {
    let mut doc = Document::with_version("1.7");
    let pages_id: ObjectId = (2, 0);
    let page_id: ObjectId = (7, 3);
    let annot_id: ObjectId = (19, 2);
    let link_id: ObjectId = (12, 0);
    let root_id: ObjectId = (10, 0);
    let parent_tree_id: ObjectId = (11, 0);
    let catalog_id: ObjectId = (1, 0);
    doc.max_id = 20;

    doc.objects.insert(
        annot_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
            "StructParent" => 1,
        }),
    );
    doc.objects.insert(
        link_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Link",
            "Pg" => page_id,
            "P" => root_id,
            "K" => vec![
                Object::Integer(4),
                Object::Dictionary(dictionary! {
                    "Type" => "OBJR",
                    "Pg" => page_id,
                    "Obj" => annot_id,
                }),
            ],
        }),
    );
    doc.objects.insert(
        parent_tree_id,
        Object::Dictionary(dictionary! {
            "Nums" => vec![
                0.into(),
                Object::Array(vec![
                    Object::Null,
                    Object::Null,
                    Object::Null,
                    Object::Null,
                    link_id.into(),
                ]),
                1.into(),
                link_id.into(),
            ],
        }),
    );
    doc.objects.insert(
        root_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![link_id.into()],
            "ParentTree" => parent_tree_id,
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "StructParents" => 0,
            "Annots" => vec![annot_id.into()],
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
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "StructTreeRoot" => root_id,
        }),
    );
    doc.trailer.set("Root", catalog_id);

    let bytes = save_doc(&mut doc);
    let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
    assert_eq!(
        val,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "Link",
                    "children": [
                        { "type": "content", "id": "p7R3_mc4" },
                        { "type": "annotation", "id": "pdfjs_internal_id_19R2" }
                    ]
                }]
            }
        })
    );
}

#[test]
fn sparse_range_reads_skip_stream_payloads_and_unrelated_pages() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let root_id = doc.new_object_id();
    let doc_elem_id = doc.new_object_id();

    let mut page_ids = Vec::new();
    let mut elem_ids = Vec::new();
    let mut pt_leaf_ids = Vec::new();
    let mut stream_sentinels: Vec<Vec<u8>> = Vec::new();
    let mut other_elem_sentinels: Vec<Vec<u8>> = Vec::new();

    // Leading padding stream pushes page objects past the 4 KiB header read window.
    let _lead_pad = doc.add_object(Stream::new(dictionary! {}, vec![b' '; 8 * 1024]));

    for idx in 0..5usize {
        let page_id = doc.new_object_id();
        let elem_id = doc.new_object_id();
        let pt_leaf = doc.new_object_id();
        let sentinel = format!("STREAM_PAYLOAD_SENTINEL_PAGE_{idx}_")
            .into_bytes()
            .into_iter()
            .cycle()
            .take(64 * 1024)
            .collect::<Vec<u8>>();
        stream_sentinels.push(sentinel.clone());

        let content_id = doc.add_object(Stream::new(dictionary! {}, sentinel));
        let alt_marker = format!("UNRELATED_PAGE_{idx}_ALT_MARKER");
        if idx != 2 {
            other_elem_sentinels.push(alt_marker.as_bytes().to_vec());
        }
        doc.objects.insert(
            elem_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructElem",
                "S" => "P",
                "Alt" => Object::string_literal(alt_marker),
                "Pg" => page_id,
                "P" => doc_elem_id,
                "K" => 0,
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
                "Contents" => content_id,
                "StructParents" => idx as i64,
            }),
        );
        doc.objects.insert(
            pt_leaf,
            Object::Dictionary(dictionary! {
                "Limits" => vec![(idx as i64).into(), (idx as i64).into()],
                "Nums" => vec![(idx as i64).into(), Object::Array(vec![elem_id.into()])],
            }),
        );
        page_ids.push(page_id);
        elem_ids.push(elem_id);
        pt_leaf_ids.push(pt_leaf);
    }

    // Trailing padding stream pushes page 0..4 objects outside the 64 KiB tail window.
    let _tail_pad = doc.add_object(Stream::new(dictionary! {}, vec![b' '; 96 * 1024]));

    // Two-level ParentTree with /Limits so binary search skips unrelated leaves.
    let left_branch = doc.add_object(dictionary! {
        "Limits" => vec![0.into(), 1.into()],
        "Kids" => vec![pt_leaf_ids[0].into(), pt_leaf_ids[1].into()],
    });
    let mid_branch = doc.add_object(dictionary! {
        "Limits" => vec![2.into(), 2.into()],
        "Kids" => vec![pt_leaf_ids[2].into()],
    });
    let right_branch = doc.add_object(dictionary! {
        "Limits" => vec![3.into(), 4.into()],
        "Kids" => vec![pt_leaf_ids[3].into(), pt_leaf_ids[4].into()],
    });
    let parent_tree_id = doc.add_object(dictionary! {
        "Kids" => vec![left_branch.into(), mid_branch.into(), right_branch.into()],
    });

    doc.objects.insert(
        doc_elem_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "Document",
            "P" => root_id,
            "K" => elem_ids.iter().map(|&id| Object::Reference(id)).collect::<Vec<_>>(),
        }),
    );
    doc.objects.insert(
        root_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![doc_elem_id.into()],
            "ParentTree" => parent_tree_id,
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|&id| Object::Reference(id)).collect::<Vec<_>>(),
            "Count" => 5,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "StructTreeRoot" => root_id,
    });
    doc.trailer.set("Root", catalog_id);

    let bytes = save_doc(&mut doc);
    let source = RecordingSource::new(&bytes);

    // Read page 3 (index 2).
    let val = read_structure(&source, bytes.len() as u64, 3).unwrap();
    assert_eq!(
        val,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "Document",
                    "children": [{
                        "role": "P",
                        "alt": "UNRELATED_PAGE_2_ALT_MARKER",
                        "children": [{ "type": "content", "id": format!("p{}R_mc0", page_ids[2].0) }]
                    }]
                }]
            }
        })
    );

    // Verify NO stream payload bytes were read on any page (including page 3!).
    for (idx, sentinel) in stream_sentinels.iter().enumerate() {
        let (start, end) = find_bytes(&bytes, sentinel);
        // Check the interior of the 64 KiB stream payload (past any read-ahead window around object headers).
        let inner_start = start + 8 * 1024;
        let inner_end = end - 8 * 1024;
        assert!(
            !source.overlaps(inner_start, inner_end),
            "page {idx} stream payload interior [{inner_start}, {inner_end}) must stay unread"
        );
    }

    // Verify unrelated pages' StructElem objects were never loaded.
    for sentinel in &other_elem_sentinels {
        let (start, end) = find_bytes(&bytes, sentinel);
        assert!(
            !source.overlaps(start, end),
            "unrelated page StructElem ({}) must not be walked",
            String::from_utf8_lossy(sentinel)
        );
    }
}

#[test]
fn indirect_k_arrays_and_multipage_mcr_filtering() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page1_id = doc.new_object_id();
    let page2_id = doc.new_object_id();
    let root_id = doc.new_object_id();
    let shared_p = doc.new_object_id();

    let indirect_p_k = doc.add_object(Object::Array(vec![
        Object::Dictionary(dictionary! { "Type" => "MCR", "Pg" => page1_id, "MCID" => 0 }),
        Object::Dictionary(dictionary! { "Type" => "MCR", "Pg" => page2_id, "MCID" => 7 }),
        Object::Dictionary(dictionary! { "Type" => "MCR", "Pg" => page1_id, "MCID" => 2 }),
    ]));
    doc.objects.insert(
        shared_p,
        Object::Dictionary(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "P" => root_id,
            "K" => indirect_p_k,
        }),
    );
    let indirect_root_k = doc.add_object(Object::Array(vec![shared_p.into()]));
    let pt_id = doc.add_object(dictionary! {
        "Nums" => vec![
            0.into(),
            Object::Array(vec![shared_p.into(), Object::Null, shared_p.into()]),
            1.into(),
            Object::Array(vec![
                Object::Null,
                Object::Null,
                Object::Null,
                Object::Null,
                Object::Null,
                Object::Null,
                Object::Null,
                shared_p.into(),
            ]),
        ],
    });
    doc.objects.insert(
        root_id,
        Object::Dictionary(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => indirect_root_k,
            "ParentTree" => pt_id,
        }),
    );
    doc.objects.insert(
        page1_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            "StructParents" => 0,
        }),
    );
    doc.objects.insert(
        page2_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            "StructParents" => 1,
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page1_id.into(), page2_id.into()], "Count" => 2
        }),
    );
    let cat_id = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
    });
    doc.trailer.set("Root", cat_id);

    let bytes = save_doc(&mut doc);
    let p1 = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
    assert_eq!(
        p1,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "children": [
                        { "type": "content", "id": format!("p{}R_mc0", page1_id.0) },
                        { "type": "content", "id": format!("p{}R_mc2", page1_id.0) },
                    ]
                }]
            }
        })
    );
    let p2 = read_structure(bytes.as_slice(), bytes.len() as u64, 2).unwrap();
    assert_eq!(
        p2,
        json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "children": [
                        { "type": "content", "id": format!("p{}R_mc7", page2_id.0) },
                    ]
                }]
            }
        })
    );
}

#[test]
fn bounds_cycles_deep_nesting_and_1mib_json_cap_return_unsupported() {
    // 1. Cyclic /P parent pointers
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let a_id = doc.new_object_id();
        let b_id = doc.new_object_id();
        let root_id = doc.new_object_id();
        doc.objects.insert(
            a_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructElem", "S" => "P", "Pg" => page_id, "P" => b_id, "K" => 0
            }),
        );
        doc.objects.insert(
            b_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructElem", "S" => "Div", "P" => a_id, "K" => vec![a_id.into()]
            }),
        );
        let pt_id = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), Object::Array(vec![a_id.into()])]
        });
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => vec![b_id.into()], "ParentTree" => pt_id
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "StructParents" => 0
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(val, json!({ "kind": "unsupported" }));
    }

    // 2. Cyclic ParentTree /Kids
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let pt_root = doc.new_object_id();
        let pt_child = doc.new_object_id();
        doc.objects.insert(
            pt_root,
            Object::Dictionary(dictionary! {
                "Limits" => vec![0.into(), 10.into()],
                "Kids" => vec![pt_child.into()],
            }),
        );
        doc.objects.insert(
            pt_child,
            Object::Dictionary(dictionary! {
                "Limits" => vec![0.into(), 10.into()],
                "Kids" => vec![pt_root.into()],
            }),
        );
        let root_id = doc.add_object(dictionary! {
            "Type" => "StructTreeRoot", "K" => vec![], "ParentTree" => pt_root
        });
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "StructParents" => 0
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(val, json!({ "kind": "unsupported" }));
    }

    // 3. Cyclic RoleMap
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let root_id = doc.new_object_id();
        let elem_id = doc.new_object_id();
        doc.objects.insert(
            elem_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructElem", "S" => "CycleA", "Pg" => page_id, "P" => root_id, "K" => 0
            }),
        );
        let pt_id = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), Object::Array(vec![elem_id.into()])]
        });
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot",
                "K" => vec![elem_id.into()],
                "ParentTree" => pt_id,
                "RoleMap" => dictionary! { "CycleA" => "CycleB", "CycleB" => "CycleA" },
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "StructParents" => 0
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(val, json!({ "kind": "unsupported" }));
    }

    // 4. Deep nesting exceeding MAX_STRUCT_DEPTH (128)
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let root_id = doc.new_object_id();
        let chain_len = MAX_STRUCT_DEPTH + 5;
        let ids: Vec<ObjectId> = (0..chain_len).map(|_| doc.new_object_id()).collect();
        for (i, &id) in ids.iter().enumerate() {
            let parent = if i == 0 { root_id } else { ids[i - 1] };
            let kid = if i + 1 < chain_len {
                Object::Array(vec![ids[i + 1].into()])
            } else {
                Object::Integer(0)
            };
            let mut dict = dictionary! {
                "Type" => "StructElem",
                "S" => "Div",
                "P" => parent,
                "K" => kid,
            };
            if i + 1 == chain_len {
                dict.set("Pg", page_id);
            }
            doc.objects.insert(id, Object::Dictionary(dict));
        }
        let leaf_id = *ids.last().unwrap();
        let pt_id = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), Object::Array(vec![leaf_id.into()])]
        });
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => vec![ids[0].into()], "ParentTree" => pt_id
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "StructParents" => 0
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(val, json!({ "kind": "unsupported" }));
    }

    // 5. Serialized JSON exceeding 1 MiB cap
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let root_id = doc.new_object_id();
        let elem_id = doc.new_object_id();
        let huge_alt = "A".repeat(MAX_OUTPUT_JSON_BYTES + 128);
        doc.objects.insert(
            elem_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructElem",
                "S" => "P",
                "Alt" => Object::string_literal(huge_alt),
                "Pg" => page_id,
                "P" => root_id,
                "K" => 0,
            }),
        );
        let pt_id = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), Object::Array(vec![elem_id.into()])]
        });
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => vec![elem_id.into()], "ParentTree" => pt_id
            }),
        );
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "StructParents" => 0
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(val, json!({ "kind": "unsupported" }));
    }

    // 6. Untagged page in a tagged PDF returns empty Root
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let pt_id = doc.add_object(dictionary! { "Nums" => vec![] });
        let root_id = doc.add_object(dictionary! {
            "Type" => "StructTreeRoot", "K" => vec![], "ParentTree" => pt_id
        });
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id, "StructTreeRoot" => root_id
        });
        doc.trailer.set("Root", cat_id);
        let bytes = save_doc(&mut doc);
        let val = read_structure(bytes.as_slice(), bytes.len() as u64, 1).unwrap();
        assert_eq!(
            val,
            json!({
                "kind": "structure",
                "tree": { "role": "Root", "children": [] }
            })
        );
    }
}
