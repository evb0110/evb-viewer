use super::read_viewer_page_slice;
use crate::page_geometry::{
    get_page_geometry, resolve_inherited_box, resolve_page_rotation, resolve_page_user_unit,
};
use crate::page_tree_ops::BoundedPdfWriter;
use crate::pdf_source::viewer::{
    appearances, read_viewer_data, read_viewer_slice, stamp, ViewerSourceSession,
};
use crate::pdf_source::{ByteSource, SourcePdf};
use crate::types::{page_tree_node_kind, PdfObjectSource, PdfRect, Result};
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn read_selected_page_slice<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    max_bytes: usize,
    prefix_len: usize,
    options: &appearances::SliceOptions,
) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    let hooks = appearances::EvbSliceHooks {
        options,
        source: &session.source,
        file_scan: None,
        large_packed_scans: false,
    };
    super::read_selected_page_slice(
        &session.source,
        len,
        &mut session.indexes,
        page_number,
        max_bytes,
        prefix_len,
        &hooks,
    )
}

fn read_stamp_slice_with_prefix<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    image_id: ObjectId,
    max_bytes: usize,
    prefix_len: usize,
) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    stamp::read_stamp_slice_with_prefix(
        &session.source,
        len,
        &mut session.indexes,
        page_number,
        image_id,
        max_bytes,
        prefix_len,
    )
}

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

    fn read_count(&self) -> usize {
        self.reads.borrow().len()
    }

    fn total_bytes_read(&self) -> u64 {
        self.reads.borrow().iter().map(|(_, len)| *len).sum()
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

fn add_spacer_stream(doc: &mut Document, bytes: usize) {
    doc.add_object(Stream::new(Dictionary::new(), vec![b' '; bytes]));
}

fn save_pdf(doc: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn load_slice(bytes: &[u8]) -> Document {
    let doc = Document::load_mem(bytes).expect("slice must be a valid PDF");
    assert_eq!(doc.get_pages().len(), 1, "slice must have exactly 1 page");
    assert!(!doc.trailer.has(b"Info"), "slice trailer must strip /Info");
    assert!(
        !doc.trailer.has(b"Encrypt"),
        "slice trailer must not have /Encrypt"
    );
    doc
}

fn rect_tuple(rect: PdfRect) -> (f64, f64, f64, f64) {
    (rect.x1, rect.y1, rect.x2, rect.y2)
}

fn slice_page_dict(doc: &Document) -> &Dictionary {
    let page_id = *doc.get_pages().get(&1).expect("page 1");
    doc.get_dictionary(page_id).expect("page 1 dict")
}

#[test]
fn preserves_inherited_resources_and_geometry_without_shadowed_ancestor_reads() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let mid_pages = doc.new_object_id();
    // Leading spacer past header/first-window reads.
    add_spacer_stream(&mut doc, 8 * 1024);

    let shadowed_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
    });
    let shadowed_blob = doc.add_object(Stream::new(
        Dictionary::new(),
        b"SHADOWED_ANCESTOR_BLOB_PAYLOAD_0123456789".repeat(256),
    ));
    // Trailing spacer past TAIL_BYTES (64 KiB) so startxref probe never overlaps shadowed_blob.
    add_spacer_stream(&mut doc, 80 * 1024);
    let root_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "FShadow" => shadowed_font },
        "XObject" => dictionary! { "XShadow" => shadowed_blob },
    });

    let active_font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let mid_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => active_font },
    });

    let content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"BT /F1 14 Tf 40 700 Td (Inherited) Tj ET".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => mid_pages,
        "Contents" => content,
    });

    doc.set_object(
        mid_pages,
        dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages,
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
            "CropBox" => vec![20.into(), 30.into(), 420.into(), 530.into()],
            "Rotate" => 90,
            "Resources" => mid_resources,
        },
    );
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(mid_pages)],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Rotate" => 180,
            "Resources" => root_resources,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let shadowed_pos =
        find_subslice(&pdf_bytes, b"SHADOWED_ANCESTOR_BLOB_PAYLOAD_").unwrap() as u64;

    let source = RecordingSource::new(&pdf_bytes);
    let sliced = read_viewer_page_slice(&source, pdf_bytes.len() as u64, 1, 256 * 1024).unwrap();

    assert!(
        !source.overlaps(shadowed_pos, shadowed_pos + 128),
        "must not read shadowed ancestor /Resources stream"
    );
    assert!(
        find_subslice(&sliced, b"SHADOWED_ANCESTOR_BLOB_PAYLOAD_").is_none(),
        "shadowed ancestor resources must not leak into slice"
    );

    let out = load_slice(&sliced);
    let page = slice_page_dict(&out);
    assert_eq!(
        resolve_page_rotation(&out, *out.get_pages().get(&1).unwrap()).unwrap(),
        90
    );
    assert_eq!(
        rect_tuple(
            resolve_inherited_box(&out, *out.get_pages().get(&1).unwrap(), b"MediaBox").unwrap()
        ),
        (0.0, 0.0, 612.0, 792.0)
    );
    assert_eq!(
        rect_tuple(
            resolve_inherited_box(&out, *out.get_pages().get(&1).unwrap(), b"CropBox").unwrap()
        ),
        (20.0, 30.0, 420.0, 530.0)
    );
    let res = out
        .resolved(page.get(b"Resources").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let fonts = out
        .resolved(res.get(b"Font").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(fonts.has(b"F1"));
    assert!(!fonts.has(b"FShadow"));
}

#[test]
fn preserves_clipped_rotation_user_unit_and_indirect_geometry() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();

    let x1 = doc.add_object(Object::Integer(-50));
    let media_box = doc.add_object(Object::Array(vec![
        Object::Reference(x1),
        Object::Integer(-40),
        Object::Integer(550),
        Object::Integer(760),
    ]));
    let crop_box = doc.add_object(Object::Array(vec![
        Object::Integer(20),
        Object::Integer(30),
        Object::Integer(420),
        Object::Integer(530),
    ]));
    let rotate_ref = doc.add_object(Object::Integer(270));
    let user_unit_ref = doc.add_object(Object::Real(2.5));
    let content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"0.2 0.4 0.8 rg 20 30 400 500 re f".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_pages,
        "MediaBox" => media_box,
        "CropBox" => crop_box,
        "Rotate" => rotate_ref,
        "UserUnit" => user_unit_ref,
        "Resources" => dictionary! {},
        "Contents" => content,
    });
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let sliced =
        read_viewer_page_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, 256 * 1024)
            .unwrap();
    let out = load_slice(&sliced);
    let out_page_id = *out.get_pages().get(&1).unwrap();
    let geom = get_page_geometry(&out, 1).unwrap();
    assert_eq!(rect_tuple(geom.media_box), (-50.0, -40.0, 550.0, 760.0));
    assert_eq!(
        geom.crop_box.map(rect_tuple),
        Some((20.0, 30.0, 420.0, 530.0))
    );
    assert_eq!(geom.rotation, 270);
    assert!((geom.user_unit - 2.5).abs() < 1e-6);
    assert_eq!(resolve_page_user_unit(&out, out_page_id).unwrap(), 2.5);
}

#[test]
fn preserves_nested_forms_and_shared_resources_cycle() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let page_resources = doc.new_object_id();

    let inner_img = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![255, 128, 0],
    ));
    let inner_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImInner" => inner_img },
            },
        },
        b"q 50 0 0 50 0 0 cm /ImInner Do Q".to_vec(),
    ));
    // Outer form deliberately shares the page's `/Resources` dict (forming a
    // legitimate real-world object cycle: page_resources -> outer_form -> page_resources).
    let outer_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceRGB", "I" => true },
            "Resources" => page_resources,
        },
        b"q 1 0 0 1 10 10 cm /FmInner Do Q".to_vec(),
    ));
    doc.set_object(
        page_resources,
        dictionary! {
            "XObject" => dictionary! {
                "FmOuter" => outer_form,
                "FmInner" => inner_form,
            },
        },
    );
    let content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q 1 0 0 1 20 20 cm /FmOuter Do Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_pages,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
        "Resources" => page_resources,
        "Contents" => content,
    });
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let sliced =
        read_viewer_page_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, 256 * 1024)
            .unwrap();
    let out = load_slice(&sliced);
    let page = slice_page_dict(&out);
    let res_ref = page.get(b"Resources").unwrap().as_reference().unwrap();
    let res = out.get_dictionary(res_ref).unwrap();
    let xobjs = out
        .resolved(res.get(b"XObject").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let outer = out
        .resolved(xobjs.get(b"FmOuter").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        outer
            .dict
            .get(b"Resources")
            .unwrap()
            .as_reference()
            .unwrap(),
        res_ref,
        "shared Resources cycle must preserve object identity"
    );
    let inner = out
        .resolved(xobjs.get(b"FmInner").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    let inner_res = inner.dict.get(b"Resources").unwrap().as_dict().unwrap();
    let inner_xobjs = inner_res.get(b"XObject").unwrap().as_dict().unwrap();
    let img = out
        .resolved(inner_xobjs.get(b"ImInner").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(img.content, vec![255, 128, 0]);
}

#[test]
fn strips_indirect_metadata_annotations_scripts_outlines_and_keeps_oc_and_output_intents() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    add_spacer_stream(&mut doc, 8 * 1024);

    let info_author = doc.add_object(Object::string_literal("SECRET_INDIRECT_INFO_AUTHOR"));
    let info_dict = doc.add_object(dictionary! { "Author" => info_author });
    let cat_meta = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<xmp>SECRET_CATALOG_XMP_METADATA_PAYLOAD</xmp>".repeat(128),
    ));
    let page_meta = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<xmp>SECRET_PAGE_XMP_METADATA_PAYLOAD</xmp>".repeat(128),
    ));
    let xobj_meta = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<xmp>SECRET_XOBJ_XMP_METADATA_PAYLOAD</xmp>".repeat(128),
    ));
    let piece_blob = doc.add_object(Stream::new(
        Dictionary::new(),
        b"SECRET_PIECEINFO_PRIVATE_BLOB".repeat(128),
    ));
    let thumb_stream = doc.add_object(Stream::new(
        dictionary! { "Subtype" => "Image", "Width" => 1, "Height" => 1, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 },
        b"SECRET_THUMBNAIL_PAYLOAD".repeat(128),
    ));
    let annot_ap = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
        b"SECRET_ANNOT_APPEARANCE_STREAM".repeat(128),
    ));
    // Trailing spacer past TAIL_BYTES (64 KiB) + FIRST_WINDOW_BYTES (4 KiB).
    add_spacer_stream(&mut doc, 80 * 1024);
    let annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        "Contents" => Object::string_literal("SECRET_ANNOT_COMMENT"),
        "AP" => dictionary! { "N" => annot_ap },
    });
    let js_action = doc.add_object(dictionary! {
        "Type" => "Action",
        "S" => "JavaScript",
        "JS" => Object::string_literal("app.alert('SECRET_JS_PAYLOAD')"),
    });
    let outline_item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("SECRET_OUTLINE_TITLE"),
    });
    let outlines = doc.add_object(dictionary! {
        "Type" => "Outlines",
        "First" => outline_item,
        "Last" => outline_item,
        "Count" => 1,
    });
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![Object::Reference(annot)],
    });

    // Optional content and OutputIntent ICC profile must survive.
    let ocg_visible = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("VisibleLayer"),
    });
    let ocg_hidden = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("HiddenLayer"),
    });
    let oc_config = doc.add_object(dictionary! {
        "BaseState" => "ON",
        "OFF" => vec![Object::Reference(ocg_hidden)],
        "Metadata" => cat_meta,
    });
    let oc_props = doc.add_object(dictionary! {
        "OCGs" => vec![Object::Reference(ocg_visible), Object::Reference(ocg_hidden)],
        "D" => oc_config,
        "Configs" => vec![dictionary! { "Name" => Object::string_literal("AlternateConfig") }.into()],
    });
    let icc_profile = doc.add_object(Stream::new(
        dictionary! {
            "N" => 3,
            "Metadata" => xobj_meta,
        },
        b"FAKE_ICC_PROFILE_BYTES_1234".to_vec(),
    ));
    let output_intent = doc.add_object(dictionary! {
        "Type" => "OutputIntent",
        "S" => "GTS_PDFX",
        "OutputConditionIdentifier" => Object::string_literal("sRGB"),
        "DestOutputProfile" => icc_profile,
    });

    let paint_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
            "OC" => ocg_hidden,
            "Metadata" => xobj_meta,
            "PieceInfo" => piece_blob,
            "Resources" => dictionary! {},
        },
        b"0 1 0 rg 0 0 50 50 re f".to_vec(),
    ));
    let content = doc.add_object(Stream::new(
        dictionary! { "Metadata" => page_meta },
        b"/OC /LVis BDC 1 0 0 rg 10 10 80 80 re f EMC /FmHidden Do".to_vec(),
    ));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_pages,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "FmHidden" => paint_form },
            "Properties" => dictionary! { "LVis" => ocg_visible },
        },
        "Contents" => content,
        "Annots" => vec![Object::Reference(annot)],
        "Metadata" => page_meta,
        "PieceInfo" => piece_blob,
        "Thumb" => thumb_stream,
        "AA" => dictionary! { "O" => js_action },
    });
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
        "Metadata" => cat_meta,
        "Outlines" => outlines,
        "OpenAction" => js_action,
        "AA" => dictionary! { "WC" => js_action },
        "AcroForm" => acroform,
        "Names" => dictionary! { "JavaScript" => js_action },
        "PageLabels" => dictionary! { "Nums" => vec![0.into(), dictionary! { "S" => "D" }.into()] },
        "OCProperties" => oc_props,
        "OutputIntents" => vec![Object::Reference(output_intent)],
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_dict);

    let pdf_bytes = save_pdf(&mut doc);
    let source = RecordingSource::new(&pdf_bytes);
    let sliced = read_viewer_page_slice(&source, pdf_bytes.len() as u64, 1, 256 * 1024).unwrap();

    for secret in [
        b"SECRET_INDIRECT_INFO_AUTHOR".as_slice(),
        b"SECRET_CATALOG_XMP_METADATA_PAYLOAD",
        b"SECRET_PAGE_XMP_METADATA_PAYLOAD",
        b"SECRET_XOBJ_XMP_METADATA_PAYLOAD",
        b"SECRET_PIECEINFO_PRIVATE_BLOB",
        b"SECRET_THUMBNAIL_PAYLOAD",
        b"SECRET_ANNOT_APPEARANCE_STREAM",
        b"SECRET_ANNOT_COMMENT",
        b"SECRET_JS_PAYLOAD",
        b"SECRET_OUTLINE_TITLE",
        b"AlternateConfig",
    ] {
        assert!(
            find_subslice(&sliced, secret).is_none(),
            "stripped payload {:?} must not appear in slice",
            String::from_utf8_lossy(secret)
        );
    }

    for unread_secret in [
        b"SECRET_CATALOG_XMP_METADATA_PAYLOAD".as_slice(),
        b"SECRET_PAGE_XMP_METADATA_PAYLOAD",
        b"SECRET_XOBJ_XMP_METADATA_PAYLOAD",
        b"SECRET_PIECEINFO_PRIVATE_BLOB",
        b"SECRET_THUMBNAIL_PAYLOAD",
        b"SECRET_ANNOT_APPEARANCE_STREAM",
    ] {
        let pos = find_subslice(&pdf_bytes, unread_secret).unwrap() as u64;
        assert!(
            !source.overlaps(pos, pos + unread_secret.len() as u64),
            "stripped stream {:?} must not be read from source",
            String::from_utf8_lossy(unread_secret)
        );
    }

    let out = load_slice(&sliced);
    let catalog = out.catalog().unwrap();
    assert!(!catalog.has(b"Outlines"));
    assert!(!catalog.has(b"AcroForm"));
    assert!(!catalog.has(b"OpenAction"));
    assert!(!catalog.has(b"AA"));
    assert!(!catalog.has(b"Names"));
    assert!(!catalog.has(b"Metadata"));
    assert!(!catalog.has(b"PageLabels"));
    assert!(catalog.has(b"OCProperties"));
    assert!(catalog.has(b"OutputIntents"));

    let out_oc = out
        .resolved(catalog.get(b"OCProperties").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(!out_oc.has(b"Configs"));
    let ocgs = out
        .resolved(out_oc.get(b"OCGs").unwrap())
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(ocgs.len(), 2);
    let oc_d = out
        .resolved(out_oc.get(b"D").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let off_ref = oc_d.get(b"OFF").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();

    // Verify OCG object identity matches between /OCProperties /D /OFF and Form /OC.
    let page = slice_page_dict(&out);
    assert!(!page.has(b"Annots"));
    assert!(!page.has(b"Metadata"));
    assert!(!page.has(b"PieceInfo"));
    assert!(!page.has(b"Thumb"));
    assert!(!page.has(b"AA"));
    let res = page.get(b"Resources").unwrap().as_dict().unwrap();
    let fm_ref = res
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"FmHidden")
        .unwrap()
        .as_reference()
        .unwrap();
    let fm = out.get_object(fm_ref).unwrap().as_stream().unwrap();
    assert_eq!(fm.dict.get(b"OC").unwrap().as_reference().unwrap(), off_ref);
    assert!(!fm.dict.has(b"Metadata"));
    assert!(!fm.dict.has(b"PieceInfo"));

    // Verify OutputIntent ICC profile stream survived intact.
    let intents = out
        .resolved(catalog.get(b"OutputIntents").unwrap())
        .unwrap()
        .as_array()
        .unwrap();
    let intent_dict = out.resolved(&intents[0]).unwrap().as_dict().unwrap();
    let prof_stream = out
        .resolved(intent_dict.get(b"DestOutputProfile").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(prof_stream.content, b"FAKE_ICC_PROFILE_BYTES_1234");
    assert!(!prof_stream.dict.has(b"Metadata"));
}

#[test]
fn avoids_parent_page_tree_via_cyclic_backlinks() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let page1_id = doc.new_object_id();
    let page2_id = doc.new_object_id();
    add_spacer_stream(&mut doc, 8 * 1024);

    let unrelated_blob = doc.add_object(Stream::new(
        Dictionary::new(),
        b"UNRELATED_PAGE2_BACKLINK_SENTINEL".repeat(256),
    ));
    add_spacer_stream(&mut doc, 80 * 1024);
    let form_with_backlinks = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
            "Parent" => root_pages,
            "Resources" => dictionary! {
                "Properties" => dictionary! {
                    "BackToRoot" => root_pages,
                    "BackToPage1" => page1_id,
                    "BackToPage2" => page2_id,
                },
            },
        },
        b"0 0 1 rg 0 0 20 20 re f".to_vec(),
    ));
    let c1 = doc.add_object(Stream::new(Dictionary::new(), b"/FmBack Do".to_vec()));
    doc.set_object(
        page1_id,
        dictionary! {
            "Type" => "Page",
            // Deliberately cyclic /Parent pointing to itself!
            "Parent" => page1_id,
            "Contents" => c1,
            "Resources" => dictionary! {
                "XObject" => dictionary! { "FmBack" => form_with_backlinks },
            },
        },
    );
    doc.set_object(
        page2_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => unrelated_blob,
            "Resources" => dictionary! {},
        },
    );
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
            "Count" => 2,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let p2_pos = find_subslice(&pdf_bytes, b"UNRELATED_PAGE2_BACKLINK_SENTINEL").unwrap() as u64;
    let source = RecordingSource::new(&pdf_bytes);
    let sliced = read_viewer_page_slice(&source, pdf_bytes.len() as u64, 1, 256 * 1024).unwrap();

    assert!(
        !source.overlaps(p2_pos, p2_pos + 128),
        "cyclic backlink must never read unrelated page 2 content stream"
    );
    assert!(find_subslice(&sliced, b"UNRELATED_PAGE2_BACKLINK_SENTINEL").is_none());

    let out = load_slice(&sliced);
    let out_page_id = *out.get_pages().get(&1).unwrap();
    assert_eq!(
        rect_tuple(resolve_inherited_box(&out, out_page_id, b"MediaBox").unwrap()),
        (0.0, 0.0, 400.0, 400.0)
    );
}

#[test]
fn rejects_unsupported_unreadable_cyclic_and_oversized_payloads() {
    // 1. Corrupt / non-PDF bytes
    assert!(read_viewer_page_slice(b"not a pdf".as_slice(), 9, 1, 64 * 1024).is_err());

    // 2. Encrypted PDF
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! {},
        });
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        let encrypt = doc.add_object(dictionary! { "Filter" => "Standard", "V" => 2 });
        doc.trailer.set("Root", catalog);
        doc.trailer.set("Encrypt", encrypt);
        let bytes = save_pdf(&mut doc);
        let err =
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
    }

    // 3. External stream (/F)
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let ext = doc.add_object(Stream::new(
            dictionary! { "F" => Object::string_literal("external.bin") },
            Vec::new(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Contents" => ext,
            "Resources" => dictionary! {},
        });
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);
        assert!(
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).is_err()
        );
    }

    // 4. Crypt-filtered stream
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let crypt = doc.add_object(Stream::new(
            dictionary! { "Filter" => "Crypt" },
            b"abc".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Contents" => crypt,
            "Resources" => dictionary! {},
        });
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);
        let err =
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
    }

    // 5. Indirect reference alias cycle
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let a = doc.new_object_id();
        let b = doc.new_object_id();
        doc.set_object(a, Object::Reference(b));
        doc.set_object(b, Object::Reference(a));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => a,
        });
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);
        assert!(
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).is_err()
        );
    }

    // 6. Page tree /Kids cycle
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let child_pages = doc.new_object_id();
        doc.set_object(
            child_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(root_pages)], "Count" => 1 },
        );
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(child_pages)], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);
        assert!(
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).is_err()
        );
    }

    // 7. Malformed /Contents (cyclic array & non-stream) + out-of-range page + max_bytes admission
    {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let bad_contents = doc.new_object_id();
        doc.set_object(
            bad_contents,
            Object::Array(vec![Object::Reference(bad_contents)]),
        );
        add_spacer_stream(&mut doc, 8 * 1024);
        let big_stream = doc.add_object(Stream::new(
            Dictionary::new(),
            b"OVERSIZED_STREAM_BODY_MARKER_".repeat(512),
        ));
        add_spacer_stream(&mut doc, 80 * 1024);
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Contents" => bad_contents,
            "Resources" => dictionary! {},
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Contents" => big_stream,
            "Resources" => dictionary! {},
        });
        doc.set_object(
            root_pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(p1), Object::Reference(p2)], "Count" => 2 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);

        assert!(
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 0, 64 * 1024).is_err()
        );
        assert!(
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 3, 64 * 1024).is_err()
        );
        // Contents that contain themselves are left out, and the page says so.
        let cyclic =
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 64 * 1024).unwrap();
        let cyclic = Document::load_mem(&cyclic).unwrap();
        let page = cyclic
            .get_dictionary(cyclic.page_iter().next().unwrap())
            .unwrap();
        assert!(page.has(b"EVBPartial"));
        assert!(cyclic
            .get_page_contents(cyclic.page_iter().next().unwrap())
            .is_empty());

        // Stream admission rejects before reading oversized stream body past the 4 KiB header window!
        let marker_pos = find_subslice(&bytes, b"OVERSIZED_STREAM_BODY_MARKER_").unwrap() as u64;
        let source = RecordingSource::new(&bytes);
        let err = read_viewer_page_slice(&source, bytes.len() as u64, 2, 4096).unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::TooLarge)
        );
        assert!(
            !source.overlaps(marker_pos + 5 * 1024, marker_pos + 12 * 1024),
            "oversized stream payload must be rejected before copying bytes"
        );

        // Exact tight max_bytes triggers bounded writer TooLarge.
        let full =
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 2, 64 * 1024).unwrap();
        let err_tight = read_viewer_page_slice(
            bytes.as_slice(),
            bytes.len() as u64,
            2,
            full.len().saturating_sub(1),
        )
        .unwrap_err();
        assert_eq!(
            err_tight.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::TooLarge)
        );
    }
}

#[test]
fn extracts_compressed_object_stream_page_without_reading_unrelated_objstm() {
    // Build a PDF 1.5 with two Object Streams: ObjStm 10 holds page 1's
    // objects, ObjStm 20 holds page 2's objects (which must stay unread).
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: BTreeMap<u32, (u8, u64, u16)> = BTreeMap::new();

    let push_obj =
        |pdf: &mut Vec<u8>, offsets: &mut BTreeMap<u32, (u8, u64, u16)>, num: u32, body: &[u8]| {
            let off = pdf.len() as u64;
            offsets.insert(num, (1, off, 0));
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        };

    // 1: Catalog, 2: Pages, 3: Page1 content stream, 4: Page2 content stream
    push_obj(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        2,
        b"<< /Type /Pages /Kids [11 0 R 21 0 R] /Count 2 >>",
    );
    let c1 = b"BT /F1 12 Tf 10 10 Td (CompressedObjStm) Tj ET";
    push_obj(
        &mut pdf,
        &mut offsets,
        3,
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            c1.len(),
            std::str::from_utf8(c1).unwrap()
        )
        .as_bytes(),
    );
    // Spacer before unread objects so header/first-window reads don't overlap them.
    let lead_pad = vec![b' '; 8 * 1024];
    let mut lead_body = format!("<< /Length {} >>\nstream\n", lead_pad.len()).into_bytes();
    lead_body.extend_from_slice(&lead_pad);
    lead_body.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, &mut offsets, 5, &lead_body);

    let c2 = b"UNRELATED_COMPRESSED_PAGE2_STREAM".repeat(256);
    let mut c2_body = format!("<< /Length {} >>\nstream\n", c2.len()).into_bytes();
    c2_body.extend_from_slice(&c2);
    c2_body.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, &mut offsets, 4, &c2_body);

    // ObjStm 20: holds 21 (Page2) + padding, followed by an 80 KiB trailing spacer
    // so TAIL_BYTES (64 KiB) never touches ObjStm 20 or stream 4.
    let o21 = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Extra ({}) >>",
        "UNRELATED_OBJSTM20_SENTINEL_".repeat(256)
    );
    let h20 = "21 0 ";
    let mut s20 = h20.as_bytes().to_vec();
    s20.extend_from_slice(o21.as_bytes());
    let mut b20 = format!(
        "<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n",
        h20.len(),
        s20.len()
    )
    .into_bytes();
    b20.extend_from_slice(&s20);
    b20.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, &mut offsets, 20, &b20);
    offsets.insert(21, (2, 20, 0));

    let trail_pad = vec![b' '; 80 * 1024];
    let mut trail_body = format!("<< /Length {} >>\nstream\n", trail_pad.len()).into_bytes();
    trail_body.extend_from_slice(&trail_pad);
    trail_body.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, &mut offsets, 6, &trail_body);

    // ObjStm 10: holds 11 (Page1), 12 (Resources1), 13 (Font1)
    let o11 = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources 12 0 R /Contents 3 0 R >>";
    let o12 = b"<< /Font << /F1 13 0 R >> >>";
    let o13 = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let h10 = format!(
        "11 0 12 {} 13 {} ",
        o11.len() + 1,
        o11.len() + 1 + o12.len() + 1
    );
    let mut s10 = h10.as_bytes().to_vec();
    s10.extend_from_slice(o11);
    s10.push(b'\n');
    s10.extend_from_slice(o12);
    s10.push(b'\n');
    s10.extend_from_slice(o13);
    let mut b10 = format!(
        "<< /Type /ObjStm /N 3 /First {} /Length {} >>\nstream\n",
        h10.len(),
        s10.len()
    )
    .into_bytes();
    b10.extend_from_slice(&s10);
    b10.extend_from_slice(b"\nendstream");
    push_obj(&mut pdf, &mut offsets, 10, &b10);
    offsets.insert(11, (2, 10, 0));
    offsets.insert(12, (2, 10, 1));
    offsets.insert(13, (2, 10, 2));

    // XRef stream 30
    let xref_offset = pdf.len() as u64;
    offsets.insert(30, (1, xref_offset, 0));
    let size = 31u32;
    let mut xref_data = Vec::with_capacity(size as usize * 7);
    for num in 0..size {
        if num == 0 {
            xref_data.extend_from_slice(&[0, 0, 0, 0, 0, 0xFF, 0xFF]);
        } else if let Some(&(kind, f2, f3)) = offsets.get(&num) {
            xref_data.push(kind);
            xref_data.extend_from_slice(&(f2 as u32).to_be_bytes());
            xref_data.extend_from_slice(&f3.to_be_bytes());
        } else {
            xref_data.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
        }
    }
    pdf.extend_from_slice(
        format!(
            "30 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            xref_data.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref_data);
    pdf.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
    );

    let p2_objstm_pos = find_subslice(&pdf, b"UNRELATED_OBJSTM20_SENTINEL_").unwrap() as u64;
    let p2_stream_pos = find_subslice(&pdf, b"UNRELATED_COMPRESSED_PAGE2_STREAM").unwrap() as u64;

    let source = RecordingSource::new(&pdf);
    let sliced = read_viewer_page_slice(&source, pdf.len() as u64, 1, 256 * 1024).unwrap();
    assert!(
        !source.overlaps(p2_objstm_pos, p2_objstm_pos + 1024),
        "must not read unrelated ObjStm"
    );
    assert!(
        !source.overlaps(p2_stream_pos, p2_stream_pos + 512),
        "must not read unrelated page 2 stream"
    );

    let out = load_slice(&sliced);
    assert!(find_subslice(&sliced, b"CompressedObjStm").is_some());
    let page = slice_page_dict(&out);
    let res = out
        .resolved(page.get(b"Resources").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(res.get(b"Font").unwrap().as_dict().unwrap().has(b"F1"));
}

#[test]
fn synthetic_1200_page_pdf_reads_bounded_ranges_and_zero_unrelated_large_streams() {
    let page_count = 1200usize;
    let target_page = 777u32;
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    // Spacer past root_pages' power-of-two object read window (~32 KiB for 1200
    // /Kids entries) so page 1's large stream is strictly outside root_pages' read.
    add_spacer_stream(&mut doc, 32 * 1024);
    let mut kids = Vec::with_capacity(page_count);
    let mut large_markers: Vec<(usize, Vec<u8>)> = Vec::new();

    for idx in 0..page_count {
        let pnum = idx + 1;
        let is_target = pnum == target_page as usize;
        let payload = if is_target {
            b"0.1 0.2 0.3 rg 10 10 80 80 re f % TARGET_PAGE_777_UNIQUE".to_vec()
        } else if idx % 10 == 0 {
            let tag = format!("UNRELATED_BIG_PAGE_{pnum:04}_");
            large_markers.push((pnum, tag.as_bytes().to_vec()));
            let mut big = tag.into_bytes();
            big.resize(16 * 1024, b'X');
            big
        } else {
            format!("0 0 10 10 re f % p{pnum}").into_bytes()
        };
        let content_id = doc.add_object(Stream::new(Dictionary::new(), payload));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {},
        });
        kids.push(Object::Reference(page_id));
    }

    add_spacer_stream(&mut doc, 80 * 1024);
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_count as i64,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let source = RecordingSource::new(&pdf_bytes);
    let sliced =
        read_viewer_page_slice(&source, pdf_bytes.len() as u64, target_page, 256 * 1024).unwrap();

    assert!(
        source.read_count() <= 32,
        "expected bounded range reads on 1200-page PDF, got {} reads",
        source.read_count()
    );
    assert!(
        source.total_bytes_read() < (pdf_bytes.len() as u64) / 10,
        "expected sparse reads ({} bytes read vs {} total)",
        source.total_bytes_read(),
        pdf_bytes.len()
    );
    for (pnum, tag) in &large_markers {
        let pos = find_subslice(&pdf_bytes, tag).unwrap() as u64;
        // Any distant page must have zero overlap even from FIRST_WINDOW_BYTES
        // (4 KiB) reads of target_page; adjacent pages must never have their
        // stream bodies read past the 4 KiB window.
        let probe_start = if (*pnum as i64 - i64::from(target_page)).abs() <= 10 {
            pos + 4096
        } else {
            pos + 64
        };
        assert!(
            !source.overlaps(probe_start, pos + 15 * 1024),
            "must not read unrelated large stream of page {pnum}"
        );
        assert!(find_subslice(&sliced, tag).is_none());
    }
    assert!(find_subslice(&sliced, b"TARGET_PAGE_777_UNIQUE").is_some());
    let _out = load_slice(&sliced);
}

#[test]
fn slices_repo_fixtures_including_compound_paint_and_malformed_viewport() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    for rel in [
        "viewer/compound-paint.pdf",
        "optimize-typeset-photo.pdf",
        "optimize-searchable-ccitt.pdf",
    ] {
        let bytes = fs::read(fixtures.join(rel)).unwrap();
        let orig = Document::load_mem(&bytes).unwrap();
        for page_num in 1..=orig.get_pages().len() as u32 {
            let sliced = read_viewer_page_slice(
                bytes.as_slice(),
                bytes.len() as u64,
                page_num,
                4 * 1024 * 1024,
            )
            .unwrap_or_else(|e| panic!("{rel} page {page_num} failed: {e}"));
            let out = load_slice(&sliced);
            let orig_geom = get_page_geometry(&orig, page_num).unwrap();
            let slice_geom = get_page_geometry(&out, 1).unwrap();
            assert_eq!(
                rect_tuple(slice_geom.media_box),
                rect_tuple(orig_geom.media_box)
            );
            assert_eq!(
                slice_geom.crop_box.map(rect_tuple),
                orig_geom.crop_box.map(rect_tuple)
            );
            assert_eq!(slice_geom.rotation, orig_geom.rotation);
            assert_eq!(slice_geom.user_unit, orig_geom.user_unit);
        }
    }
    let bytes = fs::read(fixtures.join("public-malformed-viewport.pdf")).unwrap();
    let sliced =
        read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 256 * 1024).unwrap();
    let _out = load_slice(&sliced);
    assert!(read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 2, 256 * 1024).is_err());
}

#[test]
fn balanced_1200_page_tree_reads_bounded_ranges_and_zero_unrelated_branches() {
    let branches = 12usize;
    let pages_per_branch = 100usize;
    let target_page = 955u32; // branch 9 (0-based), slot 54
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let mut root_kids = Vec::with_capacity(branches);
    let mut branch_markers: Vec<(usize, Vec<u8>)> = Vec::new();

    for branch in 0..branches {
        let branch_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(pages_per_branch);
        for slot in 0..pages_per_branch {
            let pnum = branch * pages_per_branch + slot + 1;
            let payload = if pnum == target_page as usize {
                b"0.2 0.6 0.2 rg 0 0 90 90 re f % BALANCED_TARGET_955".to_vec()
            } else if slot == 50 {
                let tag = format!("UNRELATED_BRANCH_{branch:02}_BIG_");
                branch_markers.push((branch, tag.as_bytes().to_vec()));
                let mut big = tag.into_bytes();
                big.resize(24 * 1024, b'Z');
                big
            } else {
                format!("0 0 5 5 re f % bp{pnum}").into_bytes()
            };
            let content_id = doc.add_object(Stream::new(Dictionary::new(), payload));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => branch_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => dictionary! {},
            });
            kids.push(Object::Reference(page_id));
        }
        doc.set_object(
            branch_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages,
                "Kids" => kids,
                "Count" => pages_per_branch as i64,
            },
        );
        root_kids.push(Object::Reference(branch_id));
    }
    add_spacer_stream(&mut doc, 80 * 1024);
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => root_kids,
            "Count" => (branches * pages_per_branch) as i64,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let source = RecordingSource::new(&pdf_bytes);
    let sliced =
        read_viewer_page_slice(&source, pdf_bytes.len() as u64, target_page, 256 * 1024).unwrap();

    assert!(
        source.read_count() <= 40,
        "expected bounded range reads on balanced 1200-page tree, got {}",
        source.read_count()
    );
    for (branch, tag) in &branch_markers {
        if *branch == 9 {
            continue;
        }
        let pos = find_subslice(&pdf_bytes, tag).unwrap() as u64;
        assert!(
            !source.overlaps(pos + 64, pos + 20 * 1024),
            "must not read unrelated branch {branch} large stream"
        );
        assert!(find_subslice(&sliced, tag).is_none());
    }
    assert!(find_subslice(&sliced, b"BALANCED_TARGET_955").is_some());
    let _out = load_slice(&sliced);
}

#[test]
fn preserves_indirect_stream_filter_and_strips_direct_embedded_action() {
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let filter_ref = doc.add_object(Object::Name(b"ASCIIHexDecode".to_vec()));
    // Hex for "0 0 10 10 re f"
    let hex_body = b"3020302031302031302072652066>".to_vec();
    let len_ref = doc.add_object(Object::Integer(hex_body.len() as i64));
    let content = doc.add_object(Stream::new(
        dictionary! {
            "Filter" => filter_ref,
            "Length" => len_ref,
        },
        hex_body,
    ));
    let gs = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => 0.5_f32,
        "RogueAction" => dictionary! {
            "Type" => "Action",
            "S" => "JavaScript",
            "JS" => Object::string_literal("SECRET_EMBEDDED_ACTION_JS"),
        },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_pages,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {
            "ExtGState" => dictionary! { "G1" => gs },
        },
        "Contents" => content,
    });
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);

    let pdf_bytes = save_pdf(&mut doc);
    let sliced =
        read_viewer_page_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, 256 * 1024)
            .unwrap();
    assert!(
        find_subslice(&sliced, b"SECRET_EMBEDDED_ACTION_JS").is_none(),
        "direct embedded /Type /Action dictionary must be stripped"
    );
    let out = load_slice(&sliced);
    let page = slice_page_dict(&out);
    let stream = out
        .resolved(page.get(b"Contents").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    let filter = out.resolved(stream.dict.get(b"Filter").unwrap()).unwrap();
    assert_eq!(filter.as_name().unwrap(), b"ASCIIHexDecode");
    assert_eq!(stream.decompressed_content().unwrap(), b"0 0 10 10 re f");
}

#[test]
fn viewer_only_recovers_unambiguous_page_tree_nodes_without_type() {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let branch = doc.new_object_id();
    let content = doc.add_object(Stream::new(dictionary! {}, b"0 0 100 100 re f".to_vec()));
    let page = doc.add_object(dictionary! {
        "Parent" => branch,
        "Contents" => content,
    });
    doc.set_object(
        branch,
        dictionary! {
            "Kids" => vec![page.into()],
            "Parent" => pages,
            "Count" => 1,
        },
    );
    doc.set_object(
        pages,
        dictionary! {
            "MediaBox" => vec![0.into(), 0.into(), 120.into(), 240.into()],
            "Kids" => vec![branch.into()],
            "Count" => 1,
        },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let bytes = save_pdf(&mut doc);
    let len = bytes.len() as u64;
    let query = |q: &str| {
        let response = read_viewer_data(bytes.as_slice(), len, q.as_bytes()).unwrap();
        serde_json::from_slice::<serde_json::Value>(&response).unwrap()
    };
    assert_eq!(query(r#"{"kind":"document"}"#)["pageCount"], 1);
    assert_eq!(
        query(r#"{"kind":"page","pageNumber":1}"#)["view"],
        serde_json::json!([0.0, 0.0, 120.0, 240.0])
    );
    assert_eq!(
        query(&format!(
            r#"{{"kind":"pageIndex","ref":{{"num":{},"gen":0}}}}"#,
            page.0
        ))["pageIndex"],
        0
    );
    let slice = read_viewer_page_slice(bytes.as_slice(), len, 1, 65536).unwrap();
    let out = load_slice(&slice);
    assert!(slice_page_dict(&out).has(b"Contents"));
    // This tolerance belongs only to the viewer. Mutation and validation
    // still see the author's original untyped page tree.
    assert!(page_tree_node_kind(doc.get_dictionary(pages).unwrap()).is_err());

    for kind in [Object::Name(b"Font".to_vec()), Object::Integer(3)] {
        doc.get_dictionary_mut(page).unwrap().set("Type", kind);
        let invalid = save_pdf(&mut doc);
        assert!(
            read_viewer_page_slice(invalid.as_slice(), invalid.len() as u64, 1, 65536).is_err()
        );
    }
    doc.get_dictionary_mut(page).unwrap().remove(b"Type");
    doc.get_dictionary_mut(page).unwrap().set("Count", 2);
    let ambiguous = save_pdf(&mut doc);
    assert!(
        read_viewer_page_slice(ambiguous.as_slice(), ambiguous.len() as u64, 1, 65536).is_err()
    );
}

#[test]
fn group_list_without_a_default_config_keeps_the_page_renderable() {
    for default in [None, Some(Object::Null)] {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let group = doc.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("Layer"),
        });
        let content = doc.add_object(Stream::new(
            dictionary! {},
            b"/OC /Drawing BDC 0 0 100 100 re f EMC".to_vec(),
        ));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(),0.into(),100.into(),100.into()],
            "Resources" => dictionary! { "Properties" => dictionary! { "Drawing" => group } },
            "Contents" => content,
        });
        doc.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
        );
        let mut properties = dictionary! { "OCGs" => vec![group.into()] };
        if let Some(default) = default {
            properties.set("D", default);
        }
        let catalog = doc.add_object(
            dictionary! { "Type" => "Catalog", "Pages" => pages, "OCProperties" => properties },
        );
        doc.trailer.set("Root", catalog);
        let bytes = save_pdf(&mut doc);
        let slice = read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 65536).unwrap();
        let out = load_slice(&slice);
        assert!(!out.catalog().unwrap().has(b"OCProperties"));
        assert!(slice_page_dict(&out).has(b"Contents"));
    }
}

#[test]
fn widget_inheritance_is_local_masked_and_bounded() {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let field = doc.new_object_id();
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let value = doc.add_object(Object::string_literal("sensitive"));
    let widget = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "Parent" => field,
        "Rect" => vec![15.into(),45.into(),110.into(),75.into()],
    });
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Annots" => vec![widget.into()],
        "MediaBox" => vec![0.into(),0.into(),300.into(),120.into()],
    });
    doc.set_object(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
    );
    add_spacer_stream(&mut doc, 128 * 1024);
    let unrelated = doc.add_object(Stream::new(Dictionary::new(), vec![0xab; 256 * 1024]));
    add_spacer_stream(&mut doc, 128 * 1024);
    doc.set_object(
        field,
        dictionary! {
            "FT" => "Tx", "Ff" => 1 << 13, "V" => value, "AA" => unrelated,
            "Kids" => vec![widget.into(), unrelated.into()],
        },
    );
    let form = doc.add_object(dictionary! {
        "Fields" => vec![field.into(), unrelated.into()], "XFA" => unrelated,
        "DA" => Object::string_literal("/Custom 11 Tf 0 g"),
        "DR" => dictionary! { "Font" => dictionary! { "Custom" => font, "Other" => unrelated } },
    });
    let catalog =
        doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages, "AcroForm" => form });
    doc.trailer.set("Root", catalog);
    let render = |doc: &mut Document| {
        let bytes = save_pdf(doc);
        let source = RecordingSource::new(&bytes);
        let offset = find_subslice(&bytes, &[0xab; 64]).unwrap() as u64;
        let slice =
            read_viewer_slice(&source, bytes.len() as u64, 1, br#"{"intent":"display"}"#).unwrap();
        assert!(!source.overlaps(offset, offset + 256 * 1024));
        assert!(find_subslice(&slice, b"sensitive").is_none());
        assert!(find_subslice(&slice, b"/AcroForm").is_none());
        let output = load_slice(&slice);
        assert!(!slice_page_dict(&output).has(b"Annots"));
        slice
    };
    let masked = render(&mut doc);
    assert!(find_subslice(&masked, b"/PrintText 11 Tf").is_some());
    assert!(find_subslice(&masked, b"<2A2A2A2A2A2A2A2A2A> Tj").is_some());

    // Child keys win. No traversal through the other kids or their resources.
    let child = doc.get_dictionary_mut(widget).unwrap();
    child.set("Ff", 0);
    child.set("V", Object::string_literal("OK"));
    child.set("DA", Object::string_literal("/Custom 9 Tf 0 g"));
    let overridden = render(&mut doc);
    assert!(find_subslice(&overridden, b"/PrintText 9 Tf").is_some());
    assert!(find_subslice(&overridden, b"<4F4B> Tj").is_some());

    doc.get_dictionary_mut(field).unwrap().set("Parent", field);
    let cyclic = render(&mut doc);
    assert!(!slice_page_dict(&load_slice(&cyclic)).has(b"Contents"));
}

#[test]
fn viewer_slice_file_request_matches_direct_slice_and_preserves_max_bytes_admission() {
    use crate::{FileOperation, FileRequest, FileRequestIo, FileRequestRunner};
    use std::io::Write as _;

    const PREFIX_BYTES: usize = 8;

    #[derive(Clone)]
    struct MemHost<'a>(&'a [u8], &'a std::cell::RefCell<Vec<u8>>);

    impl FileRequestIo for MemHost<'_> {
        fn source_len(&self, source: u32) -> io::Result<u64> {
            if source == 0 {
                Ok(self.0.len() as u64)
            } else {
                Err(io::Error::other("missing source"))
            }
        }
        fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            if source != 0 {
                return Err(io::Error::other("missing source"));
            }
            self.0.read_at(offset, buffer)
        }
        fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()> {
            let mut output = self.1.borrow_mut();
            assert_eq!(offset, output.len() as u64);
            output.extend_from_slice(buffer);
            Ok(())
        }
        fn sink_read(&self, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            Err(io::Error::other("unexpected sink read"))
        }
    }

    // 1. BoundedPdfWriter prefix reservation, exact max_bytes payload ceiling,
    //    and bounded large-buffer growth.
    let mut writer = BoundedPdfWriter::with_prefix_and_capacity(16, PREFIX_BYTES, 16);
    assert!(!writer.limit_exceeded);
    assert_eq!(writer.bytes.len(), PREFIX_BYTES);
    assert_eq!(writer.bytes.capacity(), PREFIX_BYTES + 16);
    let ptr_before = writer.bytes.as_ptr();
    writer.write_all(b"0123456789abcdef").unwrap();
    assert!(writer.write_all(b"!").is_err());
    assert!(writer.limit_exceeded);
    let mut exact = BoundedPdfWriter::with_prefix_and_capacity(16, PREFIX_BYTES, 16);
    let exact_ptr = exact.bytes.as_ptr();
    exact.write_all(b"0123456789abcdef").unwrap();
    assert_eq!(&exact.bytes[PREFIX_BYTES..], b"0123456789abcdef");
    assert_ne!(
        ptr_before, exact_ptr,
        "separate writers own distinct buffers"
    );

    // Large prefixed writer does not double past max_bytes on a small tail overflow.
    let large_max = 2 * 1024 * 1024;
    let mut large_writer =
        BoundedPdfWriter::with_prefix_and_capacity(large_max, PREFIX_BYTES, 1024 * 1024);
    large_writer.write_all(&vec![0xAB; 1024 * 1024]).unwrap();
    large_writer.write_all(b"tail").unwrap();
    assert!(
        large_writer.bytes.capacity() <= PREFIX_BYTES + 1024 * 1024 + 512 * 1024,
        "large prefixed writer must grow in bounded steps instead of doubling, cap={}",
        large_writer.bytes.capacity()
    );

    // 2. Ordinary page with a large stream source: exact byte-for-byte parity between
    //    FileRequestRunner::execute(ReadViewerSlice) and read_viewer_slice,
    //    plus exact max_bytes payload boundary with PREFIX_BYTES reserved.
    let mut doc = Document::with_version("1.7");
    let root_pages = doc.new_object_id();
    let img_data = vec![0x5Au8; 64 * 1024];
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 128,
            "Height" => 170,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        img_data,
    ));
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q 200 0 0 200 0 0 cm /Im0 Do Q\n".to_vec(),
    ));
    let ap_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 128.into(), 170.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => img_id },
            },
        },
        b"q 128 0 0 170 0 0 cm /Im0 Do Q\n".to_vec(),
    ));
    let stamp_annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![10.into(), 10.into(), 138.into(), 180.into()],
        "F" => 4_i64,
        "AP" => dictionary! { "N" => ap_form_id },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_pages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => img_id },
        },
        "Contents" => content_id,
        "Annots" => vec![Object::Reference(stamp_annot)],
    });
    doc.set_object(
        root_pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1_i64,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages,
    });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let output = std::cell::RefCell::new(Vec::new());
    let runner = FileRequestRunner::new(MemHost(&pdf_bytes, &output));
    let stamp_tail = format!(
        r#"{{"intent":"none","stamp":{{"num":{},"gen":{}}}}}"#,
        img_id.0, img_id.1
    );
    for tail in [
        br#"{"intent":"display"}"#.as_slice(),
        br#"{"intent":"none"}"#.as_slice(),
        stamp_tail.as_bytes(),
    ] {
        let raw = read_viewer_slice(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, tail).unwrap();
        let reply = runner
            .execute(FileRequest {
                operation: FileOperation::ReadViewerSlice,
                source_count: 1,
                after_page: 0,
                pages: &[1],
                payload: tail,
            })
            .unwrap();
        assert!(reply.data.is_empty());
        assert_eq!(output.take(), raw);
    }

    // Exact max_bytes boundary holds identically with PREFIX_BYTES reserved.
    let opts = appearances::SliceOptions::default();
    let exact_raw = read_selected_page_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        256 * 1024,
        0,
        &opts,
    )
    .unwrap();
    let exact_prefixed = read_selected_page_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        exact_raw.len(),
        PREFIX_BYTES,
        &opts,
    )
    .unwrap();
    assert_eq!(&exact_prefixed[PREFIX_BYTES..], exact_raw.as_slice());
    let over_prefixed = read_selected_page_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        exact_raw.len() - 1,
        PREFIX_BYTES,
        &opts,
    )
    .unwrap_err();
    assert_eq!(
        over_prefixed
            .downcast_ref::<evb_native_support::NativeError>()
            .map(|e| e.code),
        Some(NativeErrorCode::TooLarge)
    );

    // Same exact max_bytes boundary for stamp slices with prefix reserved.
    let exact_stamp_raw = read_stamp_slice_with_prefix(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        img_id,
        256 * 1024,
        0,
    )
    .unwrap();
    let exact_stamp_prefixed = read_stamp_slice_with_prefix(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        img_id,
        exact_stamp_raw.len(),
        PREFIX_BYTES,
    )
    .unwrap();
    assert_eq!(
        &exact_stamp_prefixed[PREFIX_BYTES..],
        exact_stamp_raw.as_slice()
    );
    let over_stamp_prefixed = read_stamp_slice_with_prefix(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        img_id,
        exact_stamp_raw.len() - 1,
        PREFIX_BYTES,
    )
    .unwrap_err();
    assert_eq!(
        over_stamp_prefixed
            .downcast_ref::<evb_native_support::NativeError>()
            .map(|e| e.code),
        Some(NativeErrorCode::TooLarge)
    );
}

#[test]
fn choice_widgets_resolve_indices_locally_and_retain_the_stored_appearance_when_ambiguous() {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let export = doc.add_object(Object::string_literal("private-export"));
    let repeated = doc.add_object(Object::string_literal(vec![b'x'; 64 * 1024]));
    let label = crate::types::text_object("אב");
    let field = doc.add_object(dictionary! {
        "FT" => "Ch", "Ff" => 1 << 17, "V" => export,
        "Opt" => vec![Object::Array(vec![export.into(),Object::string_literal("ignored")]),
                       Object::Array(vec![export.into(),label])],
    });
    add_spacer_stream(&mut doc, 128 * 1024);
    let normal = doc.add_object(Stream::new(
        dictionary! { "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),20.into(),60.into()] },
        [b"% stored\n".as_slice(), &vec![b' '; 256 * 1024]].concat(),
    ));
    add_spacer_stream(&mut doc, 128 * 1024);
    let widget = doc.add_object(dictionary! {
        "Subtype" => "Widget", "Parent" => field, "Opt" => Object::Null,
        "Rect" => vec![10.into(),20.into(),30.into(),80.into()],
        "MK" => dictionary! { "R" => 90 },
        "AP" => dictionary! { "N" => normal },
    });
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Annots" => vec![widget.into()],
        "MediaBox" => vec![0.into(),0.into(),300.into(),120.into()],
    });
    doc.set_object(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages,
        "AcroForm" => dictionary! { "NeedAppearances" => true, "Fields" => vec![field.into()] },
    });
    doc.trailer.set("Root", catalog);
    let render = |doc: &mut Document, stored| {
        let bytes = save_pdf(doc);
        let source = RecordingSource::new(&bytes);
        let offset = find_subslice(&bytes, b"% stored").unwrap() as u64;
        let slice =
            read_viewer_slice(&source, bytes.len() as u64, 1, br#"{"intent":"display"}"#).unwrap();
        assert_eq!(source.overlaps(offset + 16384, offset + 128 * 1024), stored);
        assert_eq!(find_subslice(&slice, b"% stored").is_some(), stored);
        assert!(find_subslice(&slice, b"private-export").is_none());
        assert!(!slice_page_dict(&load_slice(&slice)).has(b"Annots"));
        slice
    };
    // A duplicate export is ambiguous without /I. An invalid index must
    // never silently select another row or replace the stored appearance.
    render(&mut doc, true);
    for indices in [vec![-1], vec![2], vec![0, 1]] {
        doc.get_dictionary_mut(field).unwrap().set(
            "I",
            indices.into_iter().map(Object::from).collect::<Vec<_>>(),
        );
        render(&mut doc, true);
    }
    doc.get_dictionary_mut(field)
        .unwrap()
        .set("I", vec![1.into()]);
    let rotated = render(&mut doc, false);
    assert!(find_subslice(&rotated, b"0 1 -1 0 ").is_some());
    assert!(find_subslice(&rotated, b"/ActualText <FEFF05D005D1>").is_some());

    // Repeated references consume the byte budget on each use, even if the
    // original object fits in a single read.
    for options in [
        vec![repeated.into(); 17],
        vec![export.into(); 1025],
        vec![Object::Array(vec![export.into()])],
    ] {
        doc.get_dictionary_mut(field).unwrap().set("Opt", options);
        render(&mut doc, true);
    }
}

/// Two pages share an indirect image dictionary. Keep the payloads away from
/// each other and the trailer so the range cache cannot hide sibling reads.
struct SharedScans {
    doc: Document,
    page: ObjectId,
    resources: ObjectId,
    images: ObjectId,
    front: ObjectId,
}

fn shared_scans() -> SharedScans {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let mut images = Dictionary::new();
    let mut kids = Vec::new();
    for name in ["Front", "Back"] {
        add_spacer_stream(&mut doc, 80 * 1024);
        let image = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 256, "Height" => 128,
                "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            },
            name.as_bytes()
                .iter()
                .copied()
                .cycle()
                .take(256 * 128 * 3)
                .collect(),
        ));
        images.set(name, image);
        let stream = doc.add_object(Stream::new(
            Dictionary::new(),
            format!("q 612 0 0 792 0 0 cm /{name} Do Q").into_bytes(),
        ));
        kids.push(
            doc.add_object(
                dictionary! { "Type" => "Page", "Parent" => pages, "Contents" => stream },
            ),
        );
    }
    add_spacer_stream(&mut doc, 80 * 1024);
    let page = kids[0];
    let front = images.get(b"Front").unwrap().as_reference().unwrap();
    let images = doc.add_object(images);
    let resources = doc.add_object(dictionary! { "XObject" => images });
    doc.set_object(pages, dictionary! {
        "Type" => "Pages", "Kids" => kids.into_iter().map(Object::from).collect::<Vec<_>>(),
        "Count" => 2, "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    SharedScans {
        doc,
        page,
        resources,
        images,
        front,
    }
}

#[test]
fn shared_scans_charge_and_read_only_the_painted_image_and_its_dependencies() {
    let SharedScans {
        mut doc,
        page,
        resources,
        front,
        ..
    } = shared_scans();
    let mask = doc.add_object(Stream::new(dictionary! {
        "Subtype" => "Image", "Width" => 256, "Height" => 128, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
    }, b"Mask".repeat(8192)));
    let subtype = doc.add_object(Object::Name(b"Image".to_vec()));
    let image = &mut doc
        .get_object_mut(front)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict;
    image.set("SMask", mask);
    image.set("Subtype", subtype);
    let font_type = doc.add_object(Object::Name(b"Type1".to_vec()));
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => font_type, "BaseFont" => "Helvetica" },
    );
    let ocg = doc
        .add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("visible") });
    let empty = doc.add_object(Dictionary::new());
    let res = doc.get_dictionary_mut(resources).unwrap();
    res.set("Font", dictionary! { "F" => font });
    res.set("Properties", dictionary! { "Layer" => ocg });
    for key in ["Pattern", "ExtGState", "Shading"] {
        res.set(key, empty);
    }
    let mut bytes = vec![b' '; 128];
    bytes.extend_from_slice(b"/OC /Layer BDC q 612 0 0 792 0 0 cm /Fr#6Fnt Do Q EMC");
    let mut scan = Stream::new(Dictionary::new(), bytes);
    scan.compress().unwrap();
    scan.dict.set(
        "Filter",
        doc.add_object(Object::Name(b"FlateDecode".to_vec())),
    );
    scan.dict.set(
        "DecodeParms",
        doc.add_object(dictionary! { "Predictor" => 1 }),
    );
    let scan = doc.add_object(scan);
    let ocr = doc.add_object(Stream::new(
        Dictionary::new(),
        b"BT /F 12 Tf 3 Tr (/Back Do) Tj ET % /Back Do".to_vec(),
    ));
    let array = doc.add_object(Object::Array(vec![scan.into(), ocr.into()]));
    let alias = doc.add_object(Object::Reference(resources));
    let first = doc.get_dictionary_mut(page).unwrap();
    first.set("Contents", array);
    first.set("Resources", alias);
    first.set(
        "Group",
        dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" },
    );

    let bytes = save_pdf(&mut doc);
    for (number, live, dead) in [(1, "Front", "Back"), (2, "Back", "Front")] {
        let source = RecordingSource::new(&bytes);
        let sibling = find_subslice(&bytes, dead.repeat(4).as_bytes()).unwrap() as u64;
        // Both streams together exceed the ceiling. Each page fits on its own.
        let result =
            read_viewer_page_slice(&source, bytes.len() as u64, number, 150 * 1024).unwrap();
        assert!(!source.overlaps(sibling + 8192, sibling + 64 * 1024));
        assert!(find_subslice(&result, live.repeat(4).as_bytes()).is_some());
        assert!(find_subslice(&result, dead.repeat(4).as_bytes()).is_none());
        assert_eq!(find_subslice(&result, b"MaskMask").is_some(), number == 1);
        SourcePdf::open_strict_verify(result.as_slice(), result.len() as u64).unwrap();
        let out = load_slice(&result);
        let r = slice_page_dict(&out)
            .get_deref(b"Resources", &out)
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(r.has(b"Font") && r.has(b"Properties"));
        let x = r.get_deref(b"XObject", &out).unwrap().as_dict().unwrap();
        assert_eq!(x.len(), 1);
        assert!(x.has(live.as_bytes()));
    }
}

#[test]
fn shared_scans_omit_both_inherited_images_when_the_page_draws_only_a_rectangle() {
    let SharedScans { mut doc, page, .. } = shared_scans();
    let paint = b"0 0 100 100 re f";
    let stream = doc.add_object(Stream::new(Dictionary::new(), paint.to_vec()));
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", stream);
    let data = save_pdf(&mut doc);
    let source = RecordingSource::new(&data);
    let result = read_viewer_page_slice(&source, data.len() as u64, 1, 64 * 1024).unwrap();
    assert!(find_subslice(&result, paint).is_some());
    for tag in [b"FrontFront".as_slice(), b"BackBack"] {
        let image = find_subslice(&data, tag).unwrap() as u64;
        assert!(!source.overlaps(image + 8192, image + 64 * 1024));
        assert!(find_subslice(&result, tag).is_none());
    }
}

#[test]
fn shared_scans_keep_every_resource_if_direct_image_use_is_uncertain() {
    let keep = |doc: &mut Document| {
        let data = save_pdf(doc);
        let result =
            read_viewer_page_slice(data.as_slice(), data.len() as u64, 1, 1024 * 1024).unwrap();
        assert!(find_subslice(&result, b"BackBack").is_some());
        let out = load_slice(&result);
        assert!(slice_page_dict(&out)
            .get(b"Resources")
            .unwrap()
            .as_reference()
            .is_ok());
    };
    let SharedScans {
        doc: original,
        page,
        resources,
        images,
        front,
    } = shared_scans();
    let mut doc = original.clone();
    for body in [
        "BI /W 1 /H 1 /CS /G /BPC 8 ID x EI /Front Do",
        "BX /FutureOp EX /Front Do",
        "unknownOp /Front Do",
        "1 /Front Do",
        "123 Do /Front Do",
        "/Front Do 42",
        "/Fr#ZZ Do /Front Do",
        "(unterminated /Front Do",
        "/S sh /Front Do",
        "10 0 d0 /Front Do",
        "/Pattern cs /Front Do",
        "/P scn /Front Do",
        "/Front Do /Back Do",
        "/Missing Do",
    ] {
        let stream = doc.add_object(Stream::new(Dictionary::new(), body.as_bytes().to_vec()));
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Contents", stream);
        keep(&mut doc);
    }
    // A simple graphics state cannot draw another picture. A soft mask can.
    let mut doc = original.clone();
    let stream = doc.add_object(Stream::new(Dictionary::new(), b"/G gs /Front Do".to_vec()));
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", stream);
    doc.get_dictionary_mut(resources).unwrap().set(
        "ExtGState",
        dictionary! { "G" => dictionary! { "ca" => 0.5, "SMask" => "None" } },
    );
    let data = save_pdf(&mut doc);
    let result = read_viewer_page_slice(data.as_slice(), data.len() as u64, 1, 150 * 1024).unwrap();
    assert!(find_subslice(&result, b"FrontFront").is_some());
    assert!(find_subslice(&result, b"BackBack").is_none());
    doc.get_dictionary_mut(resources).unwrap().set(
        "ExtGState",
        dictionary! { "G" => dictionary! { "SMask" => dictionary! { "S" => "Alpha" } } },
    );
    keep(&mut doc);

    let mut doc = original.clone();
    let a = doc.add_object(Stream::new(Dictionary::new(), b"q 612 0 0 792 0".to_vec()));
    let b = doc.add_object(Stream::new(Dictionary::new(), b"0 cm /Front Do Q".to_vec()));
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", vec![a.into(), b.into()]);
    keep(&mut doc);

    for key in [
        "Font",
        "Pattern",
        "ExtGState",
        "Shading",
        "Group",
        "Form",
        "Image",
    ] {
        let mut doc = original.clone();
        let nested = doc.add_object(Stream::new(
            dictionary! { "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()] },
            b"/Back Do".to_vec(),
        ));
        match key {
            "Form" => doc.get_dictionary_mut(images).unwrap().set("Front", nested),
            "Image" => doc
                .get_object_mut(front)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("Resources", dictionary! {}),
            "Group" => doc.get_dictionary_mut(page).unwrap().set(
                key,
                dictionary! { "S" => "Transparency", "Resources" => dictionary! {}},
            ),
            "Font" => {
                let font = dictionary! { "Subtype" => "Type3", "CharProcs" => dictionary! { "a" => nested } };
                doc.get_dictionary_mut(resources)
                    .unwrap()
                    .set(key, dictionary! { "F" => font });
            }
            _ => doc
                .get_dictionary_mut(resources)
                .unwrap()
                .set(key, dictionary! { "Entry" => nested }),
        }
        keep(&mut doc);
    }
    let mut doc = original.clone();
    let mut bytes = vec![b' '; 256 * 1024];
    bytes.extend_from_slice(b"/Front Do");
    let mut scan = Stream::new(Dictionary::new(), bytes);
    for compressed in [false, true] {
        if compressed {
            scan.compress().unwrap();
        }
        let stream = doc.add_object(scan.clone());
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Contents", stream);
        keep(&mut doc);
    }
    let mut doc = original.clone();
    let stream = doc
        .get_dictionary(page)
        .unwrap()
        .get(b"Contents")
        .unwrap()
        .clone();
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", vec![stream; 33]);
    keep(&mut doc);
    let mut doc = original.clone();
    let mut fonts = Dictionary::new();
    for i in 0..65 {
        fonts.set(
            format!("F{i}"),
            dictionary! { "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
    }
    doc.get_dictionary_mut(resources)
        .unwrap()
        .set("Font", fonts);
    keep(&mut doc);
    let mut doc = original.clone();
    let mut commands = String::new();
    for i in 0..257 {
        doc.get_dictionary_mut(images)
            .unwrap()
            .set(format!("I{i}"), front);
        commands.push_str(&format!("/I{i} Do "));
    }
    let stream = doc.add_object(Stream::new(Dictionary::new(), commands.into_bytes()));
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", stream);
    keep(&mut doc);
    for (dict, code) in [
        (
            dictionary! { "F" => Object::string_literal("external.bin") },
            NativeErrorCode::InvalidRequest,
        ),
        (
            dictionary! { "Filter" => "Crypt" },
            NativeErrorCode::Encrypted,
        ),
    ] {
        let mut doc = original.clone();
        let stream = doc.add_object(Stream::new(dict, b"/Front Do".to_vec()));
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Contents", stream);
        let bytes = save_pdf(&mut doc);
        let err = read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 1024 * 1024)
            .unwrap_err();
        assert_eq!(err.downcast_ref::<NativeError>().unwrap().code, code);
    }
}

#[test]
fn shared_scans_keep_resources_for_selected_appearances_and_live_edits() {
    let SharedScans { mut doc, page, .. } = shared_scans();
    let ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
        },
        b"/Back Do".to_vec(),
    ));
    let annot = doc.add_object(dictionary!{
        "Type" => "Annot", "Subtype" => "Stamp", "Rect" => vec![10.into(), 10.into(), 60.into(), 60.into()], "F" => 4, "AP" => dictionary! { "N" => ap },
    });
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![annot.into()]);
    let bytes = save_pdf(&mut doc);
    let id = format!("{}R", annot.0);
    // Only page content draws Front. Only the stamp draws Back.
    for (options, keep_page, keep_stamp) in [
        (serde_json::json!({ "intent": "display" }), true, true),
        (
            serde_json::json!({ "intent": "display", "annotationId": id }),
            false,
            true,
        ),
        (
            serde_json::json!({ "intent": "display", "edits": {"documents": [], "entries": [{"action": "delete", "id": id}] }}),
            true,
            false,
        ),
        (serde_json::json!({ "intent": "none" }), true, false),
    ] {
        let out = read_viewer_slice(
            bytes.as_slice(),
            bytes.len() as u64,
            1,
            options.to_string().as_bytes(),
        )
        .unwrap();
        assert_eq!(
            find_subslice(&out, b"FrontFront").is_some(),
            keep_page,
            "{options}"
        );
        assert_eq!(
            find_subslice(&out, b"BackBack").is_some(),
            keep_stamp,
            "{options}"
        );
    }
}

fn first_image_stream_bytes(doc: &Document) -> Vec<u8> {
    for object in doc.objects.values() {
        if let Object::Stream(stream) = object {
            if matches!(stream.dict.get(b"Subtype"), Ok(Object::Name(n)) if n == b"Image") {
                return stream.content.clone();
            }
        }
    }
    panic!("expected an Image XObject stream in document");
}

#[test]
fn normalizes_explicit_device_rgb_jpx_sycc_colr_in_viewer_slice_only() {
    let fixture_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scan-raster-jpx");
    let sycc_pdf = std::fs::read(fixture_dir.join("sycc444.pdf")).unwrap();
    let src_doc = Document::load_mem(&sycc_pdf).unwrap();
    let src_jp2 = first_image_stream_bytes(&src_doc);
    let colr_pos = find_subslice(&src_jp2, b"colr").expect("colr box");
    assert_eq!(&src_jp2[colr_pos + 7..colr_pos + 11], &18_u32.to_be_bytes());

    let sliced =
        read_viewer_page_slice(sycc_pdf.as_slice(), sycc_pdf.len() as u64, 1, 256 * 1024).unwrap();
    let slice_doc = load_slice(&sliced);
    let slice_jp2 = first_image_stream_bytes(&slice_doc);
    assert_eq!(slice_jp2.len(), src_jp2.len());
    assert_eq!(
        &slice_jp2[colr_pos + 7..colr_pos + 11],
        &16_u32.to_be_bytes()
    );
    let mut expected_jp2 = src_jp2.clone();
    expected_jp2[colr_pos + 7..colr_pos + 11].copy_from_slice(&16_u32.to_be_bytes());
    assert_eq!(slice_jp2, expected_jp2);

    // Adjacent unaffected JPX fixtures must pass through byte-for-byte unchanged.
    for unaffected in [
        "gray",
        "gray1",
        "gray16",
        "gray-signed",
        "gray-alpha",
        "rgb",
        "rgb16",
        "rgb-alpha",
    ] {
        let bytes = std::fs::read(fixture_dir.join(format!("{unaffected}.pdf"))).unwrap();
        let before = first_image_stream_bytes(&Document::load_mem(&bytes).unwrap());
        let out =
            read_viewer_page_slice(bytes.as_slice(), bytes.len() as u64, 1, 256 * 1024).unwrap();
        let after = first_image_stream_bytes(&load_slice(&out));
        assert_eq!(
            after, before,
            "adjacent JPX fixture {unaffected}.pdf changed"
        );
    }
}

#[test]
fn jpx_color_changes_only_for_explicit_rgb_without_a_mask_or_palette() {
    let input = include_bytes!("../../tests/fixtures/scan-raster-jpx/sycc444.pdf");
    let original = load_slice(input);
    let id = original
        .objects
        .iter()
        .find_map(|(&id, o)| {
            let stream = o.as_stream().ok()?;
            (stream.dict.get(b"Subtype").ok()?.as_name().ok()? == b"Image").then_some(id)
        })
        .unwrap();
    let samples = first_image_stream_bytes(&original);
    let colr = find_subslice(&samples, b"colr").unwrap();
    let mut expected = samples.clone();
    expected[colr + 10] = 16;
    for case in [
        "array",
        "implicit",
        "icc",
        "palette",
        "stencil",
        "mask",
        "chained",
        "alpha",
        "gray",
        "truncated",
    ] {
        let mut doc = original.clone();
        let cs = doc.add_object(vec![Object::Name(b"DeviceRGB".to_vec())]);
        let image = doc.get_object_mut(id).unwrap().as_stream_mut().unwrap();
        let dict = &mut image.dict;
        match case {
            "array" => {
                dict.set("ColorSpace", cs);
                dict.set("Filter", vec![Object::Name(b"JPXDecode".to_vec())]);
            }
            "implicit" => {
                dict.remove(b"ColorSpace");
            }
            "icc" => image.content[colr + 4] = 2,
            "palette" => image.content[colr..colr + 4].copy_from_slice(b"pclr"),
            "stencil" => dict.set("ImageMask", true),
            "mask" => dict.set("SMask", id),
            "chained" => dict.set(
                "Filter",
                vec![
                    Object::Name(b"FlateDecode".to_vec()),
                    Object::Name(b"JPXDecode".to_vec()),
                ],
            ),
            "alpha" => dict.set("SMaskInData", 1),
            "gray" => {
                let ihdr = find_subslice(&image.content, b"ihdr").unwrap();
                image.content[ihdr + 13] = 1;
            }
            "truncated" => image.content.truncate(colr + 10),
            _ => unreachable!(),
        }
        let unchanged = image.content.clone();
        let pdf = save_pdf(&mut doc);
        let slice =
            read_viewer_page_slice(pdf.as_slice(), pdf.len() as u64, 1, 256 * 1024).unwrap();
        let actual = first_image_stream_bytes(&load_slice(&slice));
        if matches!(case, "array" | "alpha") {
            assert_eq!(actual, expected, "{case}");
        } else {
            assert_eq!(actual, unchanged, "{case}");
        }
    }
}

/// A page of a scanned book that shares one `/XObject` dictionary across
/// pages keeps only the images its content and its inheriting appearances
/// paint, and keeps them all when an appearance cannot be scanned.
#[test]
fn shared_page_images_are_pruned_around_annotation_appearances() {
    fn image(doc: &mut Document, i: usize) -> ObjectId {
        let tag = format!("IMG_{i:02}_PAYLOAD_");
        doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1_i64,
                "Height" => 1_i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8_i64,
            },
            tag.repeat(256).into_bytes(),
        ))
    }
    fn appearance(doc: &mut Document, content: &[u8], resources: Option<Object>) -> ObjectId {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
        };
        if let Some(resources) = resources {
            dict.set("Resources", resources);
        }
        doc.add_object(Stream::new(dict, content.to_vec()))
    }
    // Builds the book page with annotations made by `annotations`.
    let build = |annotations: &dyn Fn(&mut Document, ObjectId, ObjectId) -> Vec<Object>| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut images = Dictionary::new();
        for i in 0..16 {
            let id = image(&mut doc, i);
            images.set(format!("Im{i}"), id);
        }
        let images_id = doc.add_object(images);
        let resources = doc.add_object(dictionary! { "XObject" => images_id });
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 100 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let annots = annotations(&mut doc, resources, images_id);
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => resources,
            "Contents" => content,
            "Annots" => annots,
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1_i64 },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let bytes = save_pdf(&mut doc);
        appearances::read_viewer_slice(
            bytes.as_slice(),
            bytes.len() as u64,
            1,
            br#"{"intent":"display"}"#,
        )
        .unwrap()
    };
    let stamp = |doc: &mut Document, normal: ObjectId| {
        Object::Reference(doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            "F" => 4_i64,
            "AP" => dictionary! { "N" => normal },
        }))
    };
    let kept = |slice: &[u8]| {
        (0..16)
            .filter(|i| find_subslice(slice, format!("IMG_{i:02}_PAYLOAD_").as_bytes()).is_some())
            .collect::<Vec<_>>()
    };

    // An appearance without resources paints the page's /Im1; an annotation
    // without an appearance is drawn by the renderer.
    let slice = build(&|doc, _, _| {
        let normal = appearance(doc, b"q 20 0 0 20 0 0 cm /Im1 Do Q", None);
        let highlight = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Highlight",
            "Rect" => vec![40.into(), 40.into(), 90.into(), 55.into()],
            "QuadPoints" => vec![40.into(), 55.into(), 90.into(), 55.into(), 40.into(), 40.into(), 90.into(), 40.into()],
            "F" => 4_i64,
        });
        vec![stamp(doc, normal), highlight.into()]
    });
    assert_eq!(kept(&slice), [0, 1]);

    // An appearance with its own images does not reach the page's.
    let slice = build(&|doc, _, _| {
        let own = image(doc, 99);
        let normal = appearance(
            doc,
            b"/Own Do",
            Some(dictionary! { "XObject" => dictionary! { "Own" => own } }.into()),
        );
        vec![stamp(doc, normal)]
    });
    assert_eq!(kept(&slice), [0]);
    assert!(find_subslice(&slice, b"IMG_99_PAYLOAD_").is_some());

    // An appearance that names the page's resources, or paints a form,
    // keeps every image.
    let slice = build(&|doc, resources, _| {
        let normal = appearance(doc, b"/Im3 Do", Some(resources.into()));
        vec![stamp(doc, normal)]
    });
    assert_eq!(kept(&slice).len(), 16);
    let slice = build(&|doc, _, images| {
        let form = appearance(doc, b"0 0 10 10 re f", None);
        if let Ok(Object::Dictionary(images)) = doc.get_object_mut(images) {
            images.set("Fm0", form);
        }
        let normal = appearance(doc, b"/Fm0 Do", None);
        vec![stamp(doc, normal)]
    });
    assert_eq!(kept(&slice).len(), 16);
}

/// Adobe forms store no picture for an unchecked box and no border colour,
/// because the page itself prints the box.
#[test]
fn an_unchecked_button_without_a_picture_adds_no_frame() {
    use crate::print_layout::{print_layout_bytes, PrintOrientation, PrintViewMode};
    use evb_pdf_tile::{SinglePageSlice, TileBackground};

    let dark_pixels = |pdf: &[u8], width: u32, height: u32| {
        let slice =
            appearances::read_viewer_slice(pdf, pdf.len() as u64, 1, br#"{"intent":"display"}"#)
                .unwrap();
        SinglePageSlice::open(slice)
            .unwrap()
            .render_tile(
                width,
                height,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, f64::from(height)],
            )
            .and_then(evb_pdf_tile::Rendered::complete)
            .unwrap()
            .chunks_exact(4)
            .filter(|pixel| pixel[..3].iter().all(|&channel| channel < 128))
            .count()
    };
    // Dark pixels on screen, then in the composed print.
    let button = |state: &str, colours: Dictionary, radio: bool| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let checked = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 40.into(), 40.into()],
            },
            b"0 g 0 0 40 40 re f".to_vec(),
        ));
        let widget = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
            "Ff" => if radio { 1_i64 << 15 } else { 0 },
            "T" => Object::string_literal("box"), "F" => 4_i64,
            "Rect" => vec![20.into(), 20.into(), 60.into(), 60.into()],
            "AS" => state, "MK" => colours,
            "AP" => dictionary! { "N" => dictionary! { "1" => checked } },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! {}, "Annots" => vec![widget.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1_i64 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let pdf = save_pdf(&mut doc);
        let printed = print_layout_bytes(
            &pdf,
            None,
            PrintViewMode::Single,
            PrintOrientation::Portrait,
        )
        .unwrap();
        [
            dark_pixels(&pdf, 100, 100),
            dark_pixels(&printed.data, 595, 842),
        ]
    };

    for radio in [false, true] {
        let empty = button("Off", dictionary! {}, radio);
        assert_eq!(empty, [0, 0], "radio {radio}: an empty box draws nothing");
        let framed = button("Off", dictionary! { "BC" => vec![0.into()] }, radio);
        assert!(
            framed.iter().all(|&count| count > 0),
            "radio {radio}: a requested border stays, got {framed:?}"
        );
        // "2" has no picture here, so the mark and its frame are drawn for it.
        let ticked = button("2", dictionary! {}, radio);
        assert!(
            ticked
                .iter()
                .zip(framed)
                .all(|(&count, frame)| count > frame),
            "radio {radio}: a ticked box keeps frame and mark, got {ticked:?}"
        );
    }
}

/// Flattened viewer/print annotations must always paint in clean page space,
/// even when the underlying page content has unmatched `Q` (stack underflow) or
/// multiple unclosed `q` operators leaving a non-identity CTM active.
#[test]
fn flatten_viewer_appearances_isolates_unbalanced_page_graphics_state() {
    use evb_pdf_tile::{SinglePageSlice, TileBackground};

    for (label, page_content) in [
        (
            "unmatched Q underflow with trailing CTM",
            b"Q 0.5 0 0 0.5 100 100 cm 0 0 1 rg 0 0 40 40 re f".as_slice(),
        ),
        (
            "nested unclosed q with active CTM",
            b"q 0.5 0 0 0.5 100 100 cm q 0 0 1 rg 0 0 40 40 re f".as_slice(),
        ),
    ] {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), page_content.to_vec()));
        let normal = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 40.into(), 40.into()],
            },
            b"1 0 0 rg 0 0 40 40 re f".to_vec(),
        ));
        let stamp = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![10.into(), 10.into(), 50.into(), 50.into()],
            "F" => 4_i64,
            "AP" => dictionary! { "N" => normal },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! {},
            "Contents" => content,
            "Annots" => vec![stamp.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1_i64 },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let pdf = save_pdf(&mut doc);

        let slice = appearances::read_viewer_slice(
            pdf.as_slice(),
            pdf.len() as u64,
            1,
            br#"{"intent":"display"}"#,
        )
        .unwrap();
        let mut page = SinglePageSlice::open(slice).unwrap();
        let rgba = page
            .render_tile(
                200,
                200,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 200.0],
            )
            .and_then(evb_pdf_tile::Rendered::complete)
            .unwrap();
        let px = |x: usize, y: usize| -> [u8; 3] {
            let i = (y * 200 + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2]]
        };

        // Stamp Rect [10, 10, 50, 50] in PDF space -> center (30, 30) -> device (30, 170).
        let annot_center = px(30, 170);
        assert!(
            annot_center[0] > 220 && annot_center[1] < 30 && annot_center[2] < 30,
            "{label}: expected red stamp at intended (30, 170), got {annot_center:?}"
        );
        // Page's own blue rect [0, 0, 40, 40] under (0.5, 0.5, +100, +100) -> PDF [100..120, 100..120]
        // -> center (110, 110) -> device (110, 90). Must remain blue, not overwritten by a displaced red stamp.
        let page_rect_center = px(110, 90);
        assert!(
            page_rect_center[2] > 220 && page_rect_center[0] < 30 && page_rect_center[1] < 30,
            "{label}: expected blue page rect at (110, 90), got {page_rect_center:?}"
        );
    }
}

#[test]
fn short_length_with_marker_like_bytes_never_renders_missing_drawing() {
    use evb_pdf_tile::{SinglePageSlice, TileBackground};

    let build_raw_pdf = |declared_len: usize, content: &[u8], trailer: &[u8]| -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        let prefix_objs: &[&[u8]] = &[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>",
        ];
        for (i, body) in prefix_objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!("4 0 obj\n<< /Length {declared_len} >>\nstream\n").as_bytes(),
        );
        pdf.extend_from_slice(content);
        pdf.extend_from_slice(trailer);
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
        );
        for off in &offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        pdf
    };

    let render_center_pixels = |pdf: &[u8]| -> Result<([u8; 3], [u8; 3])> {
        let slice =
            appearances::read_viewer_slice(pdf, pdf.len() as u64, 1, br#"{"intent":"display"}"#)?;
        let mut page = SinglePageSlice::open(slice)?;
        let rgba = page
            .render_tile(
                200,
                200,
                TileBackground::OpaqueWhite,
                [1.0, 0.0, 0.0, -1.0, 0.0, 200.0],
            )
            .and_then(evb_pdf_tile::Rendered::complete)?;
        let px = |x: usize, y: usize| -> [u8; 3] {
            let i = (y * 200 + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2]]
        };
        // Blue rect [10..90, 10..90] -> center (50, 150); Red rect [110..190, 110..190] -> center (150, 50).
        Ok((px(50, 150), px(150, 50)))
    };

    let blue_prefix = b"0 0 1 rg 10 10 80 80 re f\n";
    let red_suffix = b"1 0 0 rg 110 110 80 80 re f\n";

    // 1. Short /Length landing right before bare embedded `endstream` inside a string literal
    //    (no `endobj` / boundary): viewer must NOT truncate before the red rectangle; it recovers
    //    the full stream and draws both.
    let mut bare_marker = Vec::new();
    bare_marker.extend_from_slice(blue_prefix);
    let marker_prefix = b"/P << /Note (";
    bare_marker.extend_from_slice(marker_prefix);
    bare_marker.extend_from_slice(b"\nendstream\n) >> BDC EMC\n");
    bare_marker.extend_from_slice(red_suffix);
    let short_to_bare = blue_prefix.len() + marker_prefix.len();
    let bare_pdf = build_raw_pdf(short_to_bare, &bare_marker, b"\nendstream\nendobj\n");
    let (blue, red) = render_center_pixels(&bare_pdf).unwrap();
    assert!(
        blue[2] > 220 && blue[0] < 30,
        "expected blue rect, got {blue:?}"
    );
    assert!(
        red[0] > 220 && red[2] < 30,
        "viewer must not drop later red drawing after embedded endstream, got {red:?}"
    );

    // 2. Short /Length landing right before embedded `endstream\nendobj\n` followed by red drawing:
    //    ambiguous/non-boundary end must be refused, NEVER rendered with the red rect silently missing.
    let mut fake_endobj = Vec::new();
    fake_endobj.extend_from_slice(blue_prefix);
    fake_endobj.extend_from_slice(marker_prefix);
    fake_endobj.extend_from_slice(b"\nendstream\nendobj\n) >> BDC EMC\n");
    fake_endobj.extend_from_slice(red_suffix);
    let fake_endobj_pdf = build_raw_pdf(short_to_bare, &fake_endobj, b"\nendstream\nendobj\n");
    assert!(
        render_center_pixels(&fake_endobj_pdf).is_err(),
        "short /Length with embedded endstream+endobj before later drawing must be refused"
    );

    // 3. Healthy stream with >256-byte comment between `endstream` and `endobj` renders both rects.
    let mut healthy_content = Vec::new();
    healthy_content.extend_from_slice(blue_prefix);
    healthy_content.extend_from_slice(red_suffix);
    let long_trailer = format!("\nendstream\n% {}\nendobj\n", "c".repeat(400));
    let healthy_pdf = build_raw_pdf(
        healthy_content.len(),
        &healthy_content,
        long_trailer.as_bytes(),
    );
    let (blue, red) = render_center_pixels(&healthy_pdf).unwrap();
    assert!(
        blue[2] > 220 && blue[0] < 30,
        "expected blue rect, got {blue:?}"
    );
    assert!(
        red[0] > 220 && red[2] < 30,
        "expected red rect, got {red:?}"
    );
}
