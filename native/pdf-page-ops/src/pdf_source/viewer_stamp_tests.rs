use super::read_stamp_slice;
use crate::pdf_source::viewer::ViewerSourceSession;
use crate::pdf_source::ByteSource;
use crate::placed_image_raster::build_placed_raster_streams;
use crate::placed_images::sha256_hex;
use crate::types::PlacedImage;
use crate::types::Result;
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde_json::{json, Value};
use std::io::{self, Write};

fn read_stamp_size<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    image_id: ObjectId,
) -> Result<Value> {
    let mut session = ViewerSourceSession::request(source, len)?;
    super::read_stamp_size(
        &session.source,
        len,
        &mut session.indexes,
        page_number,
        image_id,
    )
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

fn add_spacer_stream(doc: &mut Document, bytes: usize) {
    doc.add_object(Stream::new(Dictionary::new(), vec![b' '; bytes]));
}

fn save_pdf(doc: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save synthetic pdf");
    bytes
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn load_stamp_slice(bytes: &[u8]) -> Document {
    let doc = Document::load_mem(bytes).expect("stamp slice must be a valid PDF");
    assert_eq!(doc.get_pages().len(), 1, "slice must have exactly 1 page");
    assert!(!doc.trailer.has(b"Info"));
    assert!(!doc.trailer.has(b"Encrypt"));
    doc
}

fn encode_test_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(rgba).expect("png data");
    }
    out
}

fn build_form_drawing(child_name: &str, child_id: ObjectId, content: &str) -> Stream {
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    child_name => Object::Reference(child_id),
                },
            },
        },
        content.as_bytes().to_vec(),
    )
}

fn build_evb_stamp_annot(ap_id: ObjectId) -> Dictionary {
    dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![10.into(), 20.into(), 110.into(), 120.into()],
        "F" => 4_i64,
        "EVBPlacedImage" => true,
        "EVBImageRotation" => Object::string_literal("37"),
        "AP" => dictionary! {
            "N" => Object::Reference(ap_id),
        },
    }
}

fn build_foreign_stamp_annot(ap_id: ObjectId) -> Dictionary {
    dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![10.into(), 20.into(), 110.into(), 120.into()],
        "F" => 4_i64,
        "AP" => dictionary! {
            "N" => Object::Reference(ap_id),
        },
    }
}

fn wrap_single_page_pdf(
    doc: &mut Document,
    annots: Vec<Object>,
    rotate: Option<i64>,
    extra_catalog: Option<Dictionary>,
) {
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q 1 0 0 1 0 0 cm Q".to_vec(),
    ));
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
    };
    if let Some(rot) = rotate {
        page_dict.set("Rotate", rot);
    }
    if !annots.is_empty() {
        page_dict.set("Annots", annots);
    }
    let page_id = doc.add_object(page_dict);
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1_i64,
        },
    );
    let mut catalog = extra_catalog.unwrap_or_default();
    catalog.set("Type", "Catalog");
    catalog.set("Pages", pages_id);
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);
}

fn sample_evb_image_stream(
    width: i64,
    height: i64,
    payload: Vec<u8>,
    smask: Option<ObjectId>,
) -> Stream {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => width,
        "Height" => height,
        "BitsPerComponent" => 8_i64,
        "ColorSpace" => "DeviceRGB",
        "EVBImageSourceLength" => 64_i64,
        "EVBImageSourceSHA256" => Object::string_literal("a".repeat(64)),
        "EVBImageGraphSHA256" => Object::string_literal("b".repeat(64)),
    };
    if let Some(mask_id) = smask {
        dict.set("SMask", Object::Reference(mask_id));
    }
    Stream::new(dict, payload)
}

fn sample_jpeg_stream(width: i64, height: i64, payload: Vec<u8>) -> Stream {
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width,
            "Height" => height,
            "BitsPerComponent" => 8_i64,
            "ColorSpace" => "DeviceRGB",
            "Filter" => "DCTDecode",
        },
        payload,
    )
}

#[test]
fn evb_alpha_stamp_on_rotated_page_recovers_unrotated_image_and_smask_sparsely() {
    let png_bytes = encode_test_rgba_png(
        3,
        2,
        &[
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, // row 0
            255, 255, 0, 64, 0, 255, 255, 200, 255, 0, 255, 255, // row 1
        ],
    );
    let placed = PlacedImage {
        page_index: 0,
        x: 0.1,
        y: 0.1,
        width: 0.3,
        height: 0.2,
        rotation_degrees: Some(37.0),
        mime_type: "image/png".into(),
        bytes_path: std::path::PathBuf::new(),
        bytes_base64: None,
        bytes_source_index: None,
        byte_length: png_bytes.len() as u64,
        sha256: sha256_hex(&png_bytes),
        stable_key: Some("stamp-alpha-1".into()),
        annotation_id: None,
        author: None,
        validated_bytes: std::cell::RefCell::new(None),
    };
    let (mut image_stream, mask_stream) =
        build_placed_raster_streams(png_bytes, &placed).expect("build evb png streams");
    let expected_rgb_bytes = image_stream.content.clone();
    let mask_stream = mask_stream.expect("png with alpha must emit SMask");
    let expected_alpha_bytes = mask_stream.content.clone();

    let mut doc = Document::with_version("1.7");
    add_spacer_stream(&mut doc, 8 * 1024);
    let unrelated_page_content = b"UNRELATED_PAGE_CONTENT_MARKER_0123456789".repeat(128);
    let page1_content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        unrelated_page_content.clone(),
    ));
    add_spacer_stream(&mut doc, 80 * 1024);

    let mask_id = doc.add_object(mask_stream);
    add_spacer_stream(&mut doc, 80 * 1024);
    image_stream.dict.set("SMask", Object::Reference(mask_id));
    let image_id = doc.add_object(image_stream);
    add_spacer_stream(&mut doc, 80 * 1024);

    let form_content = "q\n79.86 60.18 -60.18 79.86 10 20 cm\n/Im0 Do\nQ\n";
    let form_id = doc.add_object(build_form_drawing("Im0", image_id, form_content));
    let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));
    add_spacer_stream(&mut doc, 8 * 1024);

    let page2_marker = b"UNRELATED_PAGE_TWO_MARKER_9876543210".repeat(128);
    let page2_content_id = doc.add_object(Stream::new(Dictionary::new(), page2_marker.clone()));
    add_spacer_stream(&mut doc, 80 * 1024);

    let pages_id = doc.new_object_id();
    let page1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "CropBox" => vec![10.into(), 10.into(), 500.into(), 700.into()],
        "Rotate" => 90_i64,
        "Contents" => page1_content_id,
        "Annots" => vec![Object::Reference(stamp_id)],
    });
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => page2_content_id,
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
            "Count" => 2_i64,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let page1_content_pos =
        find_subslice(&pdf_bytes, &unrelated_page_content).expect("page1 content offset") as u64;
    let page2_content_pos =
        find_subslice(&pdf_bytes, &page2_marker).expect("page2 content offset") as u64;
    let rgb_pos =
        find_subslice(&pdf_bytes, &expected_rgb_bytes).expect("rgb payload offset") as u64;
    let alpha_pos =
        find_subslice(&pdf_bytes, &expected_alpha_bytes).expect("alpha payload offset") as u64;

    // op 54: size query reads zero unrelated page streams and never reads
    // past the 4 KiB dictionary header window of stream objects.
    let size_source = RecordingSource::new(&pdf_bytes);
    let size_json = read_stamp_size(&size_source, pdf_bytes.len() as u64, 1, image_id)
        .expect("read_stamp_size");
    assert_eq!(
        size_json,
        json!({"kind": "stampSize", "width": 3, "height": 2})
    );
    assert!(
        !size_source.overlaps(
            page1_content_pos,
            page1_content_pos + unrelated_page_content.len() as u64
        ),
        "read_stamp_size must not read page contents"
    );
    assert!(
        !size_source.overlaps(
            page2_content_pos,
            page2_content_pos + page2_marker.len() as u64
        ),
        "read_stamp_size must not read page 2"
    );
    let _ = (rgb_pos, alpha_pos);

    // op 55: slice emits a clean unrotated 1-page PDF at [0 0 3 2] with both image + SMask.
    let slice_source = RecordingSource::new(&pdf_bytes);
    let slice_bytes = read_stamp_slice(
        &slice_source,
        pdf_bytes.len() as u64,
        1,
        image_id,
        1024 * 1024,
    )
    .expect("read_stamp_slice");
    assert!(
        !slice_source.overlaps(
            page1_content_pos,
            page1_content_pos + unrelated_page_content.len() as u64
        ),
        "read_stamp_slice must not read page contents"
    );
    assert!(
        !slice_source.overlaps(
            page2_content_pos,
            page2_content_pos + page2_marker.len() as u64
        ),
        "read_stamp_slice must not read page 2"
    );

    let slice_doc = load_stamp_slice(&slice_bytes);
    let slice_page_id = *slice_doc.get_pages().get(&1).unwrap();
    let slice_page = slice_doc.get_dictionary(slice_page_id).unwrap();
    assert!(!slice_page.has(b"Rotate"), "slice page must be unrotated");
    assert!(!slice_page.has(b"CropBox"));
    assert!(!slice_page.has(b"Annots"));
    assert!(!slice_page.has(b"Group"));
    assert_eq!(
        slice_page.get(b"MediaBox").unwrap(),
        &Object::Array(vec![0.into(), 0.into(), 3.into(), 2.into()])
    );

    let content_ref = slice_page.get(b"Contents").unwrap().as_reference().unwrap();
    let content_stream = slice_doc
        .get_object(content_ref)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(content_stream.content, b"/Im0 Do\n");

    // The form lets the renderer stream a large picture together with its opacity plane.
    let form_ref = slice_page
        .get(b"Resources")
        .and_then(Object::as_dict)
        .and_then(|resources| resources.get(b"XObject"))
        .and_then(Object::as_dict)
        .and_then(|xobjects| xobjects.get(b"Im0"))
        .and_then(Object::as_reference)
        .unwrap();
    let form = slice_doc.get_object(form_ref).unwrap().as_stream().unwrap();
    assert_eq!(form.content, b"q\n3 0 0 2 0 0 cm\n/Im0 Do\nQ\n");
    let xobjects = form
        .dict
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(xobjects.len(), 1);
    let out_img_id = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
    let out_img = slice_doc
        .get_object(out_img_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(out_img.content, expected_rgb_bytes);
    assert_eq!(out_img.dict.get(b"Width").unwrap().as_i64().unwrap(), 3);
    assert_eq!(out_img.dict.get(b"Height").unwrap().as_i64().unwrap(), 2);
    assert!(!out_img.dict.has(b"EVBImageSourceLength"));
    assert!(!out_img.dict.has(b"EVBImageSourceSHA256"));
    assert!(!out_img.dict.has(b"EVBImageGraphSHA256"));

    let out_mask_id = out_img.dict.get(b"SMask").unwrap().as_reference().unwrap();
    let out_mask = slice_doc
        .get_object(out_mask_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(out_mask.content, expected_alpha_bytes);
    assert_eq!(
        out_mask.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
        b"DeviceGray"
    );
}

#[test]
fn read_stamp_size_skips_large_image_and_smask_stream_bodies() {
    let mut doc = Document::with_version("1.7");
    add_spacer_stream(&mut doc, 8 * 1024);

    let mut mask_body = vec![0x5Au8; 64 * 1024];
    let mask_tail_marker = b"SMASK_STREAM_BODY_MARKER_TAIL_123456";
    mask_body[32 * 1024..32 * 1024 + mask_tail_marker.len()].copy_from_slice(mask_tail_marker);
    let mask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 256_i64,
            "Height" => 256_i64,
            "BitsPerComponent" => 8_i64,
            "ColorSpace" => "DeviceGray",
        },
        mask_body,
    ));
    add_spacer_stream(&mut doc, 80 * 1024);

    let mut img_body = vec![0xA5u8; 64 * 1024];
    let img_tail_marker = b"IMAGE_STREAM_BODY_MARKER_TAIL_654321";
    img_body[32 * 1024..32 * 1024 + img_tail_marker.len()].copy_from_slice(img_tail_marker);
    let img_id = doc.add_object(sample_evb_image_stream(256, 256, img_body, Some(mask_id)));
    add_spacer_stream(&mut doc, 80 * 1024);

    let form_id = doc.add_object(build_form_drawing(
        "Im0",
        img_id,
        "q 256 0 0 256 0 0 cm /Im0 Do Q",
    ));
    let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));
    add_spacer_stream(&mut doc, 80 * 1024);
    wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
    let pdf_bytes = save_pdf(&mut doc);

    let mask_marker_pos =
        find_subslice(&pdf_bytes, mask_tail_marker).expect("mask tail marker") as u64;
    let img_marker_pos =
        find_subslice(&pdf_bytes, img_tail_marker).expect("img tail marker") as u64;

    let size_source = RecordingSource::new(&pdf_bytes);
    let size = read_stamp_size(&size_source, pdf_bytes.len() as u64, 1, img_id).unwrap();
    assert_eq!(
        size,
        json!({"kind": "stampSize", "width": 256, "height": 256})
    );
    assert!(
        !size_source.overlaps(
            mask_marker_pos,
            mask_marker_pos + mask_tail_marker.len() as u64
        ),
        "read_stamp_size must not read SMask stream body"
    );
    assert!(
        !size_source.overlaps(
            img_marker_pos,
            img_marker_pos + img_tail_marker.len() as u64
        ),
        "read_stamp_size must not read Image stream body"
    );
}

#[test]
fn foreign_nested_form_jpeg_stamp_recovers_intrinsic_unrotated_slice() {
    let mut doc = Document::with_version("1.7");
    let fake_jpeg = b"\xFF\xD8\xFF\xE0FOREIGN_JPEG_BYTES_0123456789\xFF\xD9".to_vec();
    let mut img = sample_jpeg_stream(320, 240, fake_jpeg.clone());
    img.dict
        .set("Filter", vec![Object::Name(b"DCTDecode".to_vec())]);
    let img_id = doc.add_object(img);
    let inner_form_id = doc.add_object(build_form_drawing(
        "ImInner",
        img_id,
        "q 0 100 -100 0 100 0 cm /ImInner Do Q",
    ));
    let outer_form_id = doc.add_object(build_form_drawing(
        "FmOuter",
        inner_form_id,
        "q 1 0 0 1 0 0 cm /FmOuter Do Q",
    ));
    let stamp_id = doc.add_object(build_foreign_stamp_annot(outer_form_id));
    wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], Some(270), None);
    let pdf_bytes = save_pdf(&mut doc);

    let size = read_stamp_size(pdf_bytes.as_slice(), pdf_bytes.len() as u64, 1, img_id)
        .expect("read_stamp_size");
    assert_eq!(
        size,
        json!({"kind": "stampSize", "width": 320, "height": 240})
    );

    let slice = read_stamp_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        img_id,
        64 * 1024,
    )
    .expect("read_stamp_slice");
    let slice_doc = load_stamp_slice(&slice);
    assert_eq!(
        slice_doc.objects.len(),
        5,
        "only Catalog, Pages, Page, Content, Image"
    );
    let out_img = slice_doc.get_object((5, 0)).unwrap().as_stream().unwrap();
    assert_eq!(out_img.content, fake_jpeg);
    assert_eq!(
        out_img.dict.get(b"Filter").unwrap(),
        &Object::Array(vec![Object::Name(b"DCTDecode".to_vec())])
    );
}

#[test]
fn strips_scripts_actions_embedded_files_ocg_metadata_and_alternates() {
    let mut doc = Document::with_version("1.7");
    let js_action = doc.add_object(dictionary! {
        "Type" => "Action",
        "S" => "JavaScript",
        "JS" => Object::string_literal("app.alert('pwn')"),
    });
    let embedded_file = doc.add_object(Stream::new(
        dictionary! { "Type" => "EmbeddedFile" },
        b"SECRET_ATTACHMENT".to_vec(),
    ));
    let ocg = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("HiddenLayer"),
    });
    let metadata = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<x:xmpmeta>PRIVATE_XMP</x:xmpmeta>".to_vec(),
    ));
    let alternate_img = doc.add_object(sample_jpeg_stream(10, 10, b"ALTERNATE_PAYLOAD".to_vec()));

    let mut smask = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2_i64,
            "Height" => 2_i64,
            "BitsPerComponent" => 8_i64,
            "ColorSpace" => "DeviceGray",
            "OC" => ocg,
            "Metadata" => metadata,
            "PieceInfo" => dictionary! { "Vendor" => "Evil" },
        },
        vec![255, 128, 64, 0],
    );
    smask.dict.set("StructParent", 7_i64);
    let smask_id = doc.add_object(smask);

    let mut img = sample_evb_image_stream(2, 2, vec![1; 12], Some(smask_id));
    img.dict.set("OC", ocg);
    img.dict.set("Metadata", metadata);
    img.dict.set("OPI", dictionary! { "1.3" => dictionary! {} });
    img.dict.set(
        "Alternates",
        vec![Object::Dictionary(dictionary! { "Image" => alternate_img })],
    );
    img.dict.set("StructParent", 9_i64);
    let img_id = doc.add_object(img);
    let form_id = doc.add_object(build_form_drawing(
        "Im0",
        img_id,
        "q 2 0 0 2 0 0 cm /Im0 Do Q",
    ));
    let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));

    let extra_catalog = dictionary! {
        "OpenAction" => js_action,
        "AA" => dictionary! { "WC" => js_action },
        "OCProperties" => dictionary! { "OCGs" => vec![Object::Reference(ocg)] },
        "Names" => dictionary! {
            "EmbeddedFiles" => dictionary! {
                "Names" => vec![Object::string_literal("a.bin"), Object::Reference(embedded_file)],
            },
        },
    };
    wrap_single_page_pdf(
        &mut doc,
        vec![Object::Reference(stamp_id)],
        None,
        Some(extra_catalog),
    );
    let pdf_bytes = save_pdf(&mut doc);

    let slice = read_stamp_slice(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        1,
        img_id,
        64 * 1024,
    )
    .expect("read_stamp_slice");
    for forbidden in [
        b"JavaScript".as_slice(),
        b"OpenAction",
        b"EmbeddedFile",
        b"SECRET_ATTACHMENT",
        b"OCProperties",
        b"HiddenLayer",
        b"PRIVATE_XMP",
        b"ALTERNATE_PAYLOAD",
        b"Alternates",
        b"PieceInfo",
        b"StructParent",
        b"/OPI",
        b"/OC ",
    ] {
        assert!(
            find_subslice(&slice, forbidden).is_none(),
            "slice must not contain {:?}",
            String::from_utf8_lossy(forbidden)
        );
    }
    let slice_doc = load_stamp_slice(&slice);
    let catalog = slice_doc.catalog().unwrap();
    assert_eq!(catalog.len(), 2, "catalog must have only /Type and /Pages");
}

#[test]
fn rejects_arbitrary_refs_other_pages_and_non_stamp_images_without_reading_them() {
    let mut doc = Document::with_version("1.7");
    add_spacer_stream(&mut doc, 8 * 1024);

    let page_img_marker = b"PAGE_CONTENT_IMAGE_SECRET_000001".repeat(64);
    let page_img_id = doc.add_object(sample_jpeg_stream(16, 16, page_img_marker.clone()));
    add_spacer_stream(&mut doc, 80 * 1024);

    let freetext_img_marker = b"FREETEXT_IMAGE_SECRET_000002".repeat(64);
    let freetext_img_id = doc.add_object(sample_jpeg_stream(16, 16, freetext_img_marker.clone()));
    let freetext_form_id = doc.add_object(build_form_drawing(
        "ImFT",
        freetext_img_id,
        "q 16 0 0 16 0 0 cm /ImFT Do Q",
    ));
    let freetext_annot_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![0.into(), 0.into(), 50.into(), 50.into()],
        "AP" => dictionary! { "N" => Object::Reference(freetext_form_id) },
    });
    add_spacer_stream(&mut doc, 80 * 1024);

    let secret_marker = b"ARBITRARY_SECRET_OBJECT_000003".repeat(64);
    let secret_obj_id = doc.add_object(Stream::new(Dictionary::new(), secret_marker.clone()));
    add_spacer_stream(&mut doc, 80 * 1024);

    let smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2_i64,
            "Height" => 2_i64,
            "BitsPerComponent" => 8_i64,
            "ColorSpace" => "DeviceGray",
        },
        vec![255; 4],
    ));
    let valid_stamp_img_id =
        doc.add_object(sample_evb_image_stream(2, 2, vec![0; 12], Some(smask_id)));
    let valid_stamp_form_id = doc.add_object(build_form_drawing(
        "Im0",
        valid_stamp_img_id,
        "q 2 0 0 2 0 0 cm /Im0 Do Q",
    ));
    let valid_stamp_id = doc.add_object(build_evb_stamp_annot(valid_stamp_form_id));
    add_spacer_stream(&mut doc, 80 * 1024);

    let page2_stamp_marker = b"PAGE_TWO_STAMP_IMAGE_SECRET_000004".repeat(64);
    let page2_stamp_img_id = doc.add_object(sample_jpeg_stream(20, 20, page2_stamp_marker.clone()));
    let page2_stamp_form_id = doc.add_object(build_form_drawing(
        "ImP2",
        page2_stamp_img_id,
        "q 20 0 0 20 0 0 cm /ImP2 Do Q",
    ));
    let page2_stamp_id = doc.add_object(build_foreign_stamp_annot(page2_stamp_form_id));
    add_spacer_stream(&mut doc, 80 * 1024);

    let pages_id = doc.new_object_id();
    let page1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "ImPage" => Object::Reference(page_img_id) },
        },
        "Annots" => vec![
            Object::Reference(freetext_annot_id),
            Object::Reference(valid_stamp_id),
        ],
    });
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Annots" => vec![Object::Reference(page2_stamp_id)],
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
            "Count" => 2_i64,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let pdf_bytes = save_pdf(&mut doc);

    let forbidden_ranges = [
        (
            "page content image",
            find_subslice(&pdf_bytes, &page_img_marker).unwrap() as u64,
            page_img_marker.len() as u64,
        ),
        (
            "freetext image",
            find_subslice(&pdf_bytes, &freetext_img_marker).unwrap() as u64,
            freetext_img_marker.len() as u64,
        ),
        (
            "arbitrary secret",
            find_subslice(&pdf_bytes, &secret_marker).unwrap() as u64,
            secret_marker.len() as u64,
        ),
        (
            "page 2 stamp image",
            find_subslice(&pdf_bytes, &page2_stamp_marker).unwrap() as u64,
            page2_stamp_marker.len() as u64,
        ),
    ];

    for bad_id in [
        (0, 0),
        page_img_id,
        freetext_img_id,
        secret_obj_id,
        smask_id,
        page2_stamp_img_id,
        (9999, 0),
    ] {
        let source = RecordingSource::new(&pdf_bytes);
        let size = read_stamp_size(&source, pdf_bytes.len() as u64, 1, bad_id)
            .expect("unsupported size returns Ok");
        assert_eq!(size, json!({"kind": "unsupported"}), "id {bad_id:?}");
        for &(label, start, len) in &forbidden_ranges {
            assert!(
                !source.overlaps(start, start + len),
                "read_stamp_size({bad_id:?}) must never read {label}"
            );
        }

        let slice_source = RecordingSource::new(&pdf_bytes);
        let err = read_stamp_slice(&slice_source, pdf_bytes.len() as u64, 1, bad_id, 64 * 1024)
            .expect_err("must reject unauthorized id");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::InvalidRequest),
            "id {bad_id:?}"
        );
        for &(label, start, len) in &forbidden_ranges {
            assert!(
                !slice_source.overlaps(start, start + len),
                "read_stamp_slice({bad_id:?}) must never read {label}"
            );
        }
    }

    // Page 2's own stamp succeeds on page 2.
    let p2_size = read_stamp_size(
        pdf_bytes.as_slice(),
        pdf_bytes.len() as u64,
        2,
        page2_stamp_img_id,
    )
    .expect("page 2 stamp size");
    assert_eq!(
        p2_size,
        json!({"kind": "stampSize", "width": 20, "height": 20})
    );
}

#[test]
fn rejects_unsupported_stamp_graphs_via_discover_stamp_image_graph() {
    // 1. Form with indirect /Group transparency group.
    {
        let mut doc = Document::with_version("1.7");
        let img_id = doc.add_object(sample_jpeg_stream(10, 10, b"JPEG".to_vec()));
        let group_id = doc.add_object(dictionary! { "Type" => "Group", "S" => "Transparency" });
        let mut form = build_form_drawing("Im0", img_id, "q 10 0 0 10 0 0 cm /Im0 Do Q");
        form.dict.set("Group", Object::Reference(group_id));
        let form_id = doc.add_object(form);
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap(),
            json!({"kind": "unsupported"})
        );
        assert!(read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024).is_err());
    }

    // 2. Non-EVB FlateDecode image (foreign non-JPEG).
    {
        let mut doc = Document::with_version("1.7");
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 10_i64,
                "Height" => 10_i64,
                "BitsPerComponent" => 8_i64,
                "ColorSpace" => "DeviceRGB",
                "Filter" => "FlateDecode",
            },
            vec![0; 16],
        ));
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 10 0 0 10 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap(),
            json!({"kind": "unsupported"})
        );
    }

    // 3. JPEG with indirect /Decode array.
    {
        let mut doc = Document::with_version("1.7");
        let decode_id = doc.add_object(vec![
            1.into(),
            0.into(),
            1.into(),
            0.into(),
            1.into(),
            0.into(),
        ]);
        let mut img = sample_jpeg_stream(10, 10, b"JPEG".to_vec());
        img.dict.set("Decode", Object::Reference(decode_id));
        let img_id = doc.add_object(img);
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 10 0 0 10 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap(),
            json!({"kind": "unsupported"})
        );
    }

    // 4. Form with multiple XObjects.
    {
        let mut doc = Document::with_version("1.7");
        let img1 = doc.add_object(sample_jpeg_stream(10, 10, b"JPEG1".to_vec()));
        let img2 = doc.add_object(sample_jpeg_stream(10, 10, b"JPEG2".to_vec()));
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "Im1" => Object::Reference(img1),
                        "Im2" => Object::Reference(img2),
                    },
                },
            },
            b"q 10 0 0 10 0 0 cm /Im1 Do Q".to_vec(),
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img1).unwrap(),
            json!({"kind": "unsupported"})
        );
    }
}

#[test]
fn enforces_dimension_pixel_and_byte_caps() {
    let cases = [
        (16_000_i64, 10_000_i64, true),  // exact 160,000,000 pixel cap
        (32768_i64, 512_i64, true),      // exact 32,768 edge
        (32769_i64, 1_i64, false),       // exceeds 32,768 edge cap
        (16_000_i64, 10_001_i64, false), // exceeds 160,000,000 pixel cap
        (0_i64, 10_i64, false),          // zero dimension
        (-4_i64, 10_i64, false),         // negative dimension
    ];

    for (w, h, allowed) in cases {
        let mut doc = Document::with_version("1.7");
        let img_id = doc.add_object(sample_jpeg_stream(w, h, b"JPEGDATA".to_vec()));
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 10 0 0 10 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);

        let size = read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap();
        let slice = read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024);
        if allowed {
            assert_eq!(size, json!({"kind": "stampSize", "width": w, "height": h}));
            assert!(slice.is_ok(), "{w}x{h} should be admitted");
        } else {
            assert_eq!(size, json!({"kind": "unsupported"}), "{w}x{h}");
            let err = slice.expect_err("must reject over-cap/invalid dimensions");
            let code = err.downcast_ref::<NativeError>().map(|e| e.code);
            let expected = if w <= 0 || h <= 0 {
                NativeErrorCode::InvalidRequest
            } else {
                NativeErrorCode::TooLarge
            };
            assert_eq!(code, Some(expected), "{w}x{h}");
        }
    }

    // max_bytes enforcement on serialized slice.
    let mut doc = Document::with_version("1.7");
    let img_id = doc.add_object(sample_jpeg_stream(10, 10, vec![0xAB; 2048]));
    let form_id = doc.add_object(build_form_drawing(
        "Im0",
        img_id,
        "q 10 0 0 10 0 0 cm /Im0 Do Q",
    ));
    let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
    wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
    let pdf = save_pdf(&mut doc);
    let err = read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 1024)
        .expect_err("must enforce max_bytes");
    assert_eq!(
        err.downcast_ref::<NativeError>().map(|e| e.code),
        Some(NativeErrorCode::TooLarge)
    );
}

#[test]
fn handles_indirect_metadata_named_and_icc_colorspaces_and_alias_chains() {
    let mut doc = Document::with_version("1.7");
    let w_id = doc.add_object(Object::Integer(64));
    let h_id = doc.add_object(Object::Integer(48));
    let bpc_id = doc.add_object(Object::Integer(8));
    let filter_id = doc.add_object(Object::Name(b"DCTDecode".to_vec()));
    let icc_meta = doc.add_object(Stream::new(Dictionary::new(), b"STRIP_ICC_META".to_vec()));
    let icc_profile_bytes = b"FAKE_ICC_PROFILE_BYTES".to_vec();
    let icc_id = doc.add_object(Stream::new(
        dictionary! {
            "N" => 3_i64,
            "Alternate" => "DeviceRGB",
            "Metadata" => icc_meta,
        },
        icc_profile_bytes.clone(),
    ));

    let img_real_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => Object::Reference(w_id),
            "Height" => Object::Reference(h_id),
            "BitsPerComponent" => Object::Reference(bpc_id),
            "ColorSpace" => "CS0",
            "Filter" => Object::Reference(filter_id),
        },
        b"JPEG_ALIAS_BYTES".to_vec(),
    ));
    let img_alias_id = doc.add_object(Object::Reference(img_real_id));

    let mut form = build_form_drawing("Im0", img_alias_id, "q 64 0 0 48 0 0 cm /Im0 Do Q");
    form.dict.set(
        "Resources",
        dictionary! {
            "XObject" => dictionary! { "Im0" => Object::Reference(img_alias_id) },
            "ColorSpace" => dictionary! {
                "CS0" => vec![Object::Name(b"ICCBased".to_vec()), Object::Reference(icc_id)],
            },
        },
    );
    let form_id = doc.add_object(form);
    let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
    wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
    let pdf = save_pdf(&mut doc);

    // Matches both the listed alias ID and the terminal image ID.
    assert_eq!(
        read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_alias_id).unwrap(),
        json!({"kind": "stampSize", "width": 64, "height": 48})
    );
    assert_eq!(
        read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_real_id).unwrap(),
        json!({"kind": "stampSize", "width": 64, "height": 48})
    );

    let slice =
        read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_alias_id, 64 * 1024).unwrap();
    assert!(
        find_subslice(&slice, b"STRIP_ICC_META").is_none(),
        "ICC profile metadata must be stripped"
    );
    let slice_doc = load_stamp_slice(&slice);
    let out_img = slice_doc.get_object((5, 0)).unwrap().as_stream().unwrap();
    assert_eq!(out_img.dict.get(b"Width").unwrap(), &Object::Integer(64));
    assert_eq!(out_img.dict.get(b"Height").unwrap(), &Object::Integer(48));
    let cs = out_img.dict.get(b"ColorSpace").unwrap().as_array().unwrap();
    assert_eq!(cs[0].as_name().unwrap(), b"ICCBased");
    let out_icc_id = cs[1].as_reference().unwrap();
    let out_icc = slice_doc
        .get_object(out_icc_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(out_icc.content, icc_profile_bytes);
    assert!(!out_icc.dict.has(b"Metadata"));
}

#[test]
fn rejects_external_streams_crypt_filters_and_encrypted_pdfs_and_skips_broken_sibling_stamps() {
    // 1. External /F stream on image.
    {
        let mut doc = Document::with_version("1.7");
        let mut img = sample_jpeg_stream(10, 10, b"JPEG".to_vec());
        img.dict.set("F", Object::string_literal("/etc/passwd"));
        let img_id = doc.add_object(img);
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 10 0 0 10 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap(),
            json!({"kind": "unsupported"})
        );
        let err = read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024)
            .expect_err("must reject /F");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::InvalidRequest)
        );
    }

    // 2. Crypt-filtered stream on EVB stamp.
    {
        let mut doc = Document::with_version("1.7");
        let mut img = sample_evb_image_stream(2, 2, vec![0; 12], None);
        img.dict.set("Filter", "Crypt");
        let img_id = doc.add_object(img);
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 2 0 0 2 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        let err = read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id)
            .expect_err("must reject /Crypt");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
        let err = read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024)
            .expect_err("must reject /Crypt");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
    }

    // 3. Broken sibling stamp before a valid stamp on the same page.
    {
        let mut doc = Document::with_version("1.7");
        let cycle_id = doc.new_object_id();
        doc.set_object(cycle_id, Object::Reference(cycle_id));
        let broken_stamp = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "AP" => dictionary! { "N" => Object::Reference(cycle_id) },
        });

        let good_img_id = doc.add_object(sample_jpeg_stream(32, 16, b"GOOD_JPEG".to_vec()));
        let good_form_id = doc.add_object(build_form_drawing(
            "Im0",
            good_img_id,
            "q 32 0 0 16 0 0 cm /Im0 Do Q",
        ));
        let good_stamp = doc.add_object(build_foreign_stamp_annot(good_form_id));

        wrap_single_page_pdf(
            &mut doc,
            vec![
                Object::Reference(broken_stamp),
                Object::Reference(good_stamp),
            ],
            None,
            None,
        );
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, good_img_id).unwrap(),
            json!({"kind": "stampSize", "width": 32, "height": 16})
        );
        let slice =
            read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, good_img_id, 64 * 1024).unwrap();
        let slice_doc = load_stamp_slice(&slice);
        assert_eq!(
            slice_doc
                .get_object((5, 0))
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            b"GOOD_JPEG"
        );
    }

    // 4. Encrypted trailer /Encrypt rejected.
    {
        let mut doc = Document::with_version("1.7");
        let img_id = doc.add_object(sample_jpeg_stream(8, 8, b"JPEG".to_vec()));
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 8 0 0 8 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_foreign_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let encrypt_id = doc.add_object(dictionary! { "Filter" => "Standard", "V" => 2_i64 });
        doc.trailer.set("Encrypt", encrypt_id);
        let pdf = save_pdf(&mut doc);
        let err = read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id)
            .expect_err("encrypted pdf must fail");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
        let err = read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024)
            .expect_err("encrypted pdf must fail");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );
    }

    // 5. Invalid SMask (non-DeviceGray, oversized, or nested SMask) rejected; valid /Matte preserved.
    {
        let mut doc = Document::with_version("1.7");
        let bad_smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2_i64,
                "Height" => 2_i64,
                "BitsPerComponent" => 8_i64,
                "ColorSpace" => "DeviceRGB",
            },
            vec![255; 12],
        ));
        let img_id = doc.add_object(sample_evb_image_stream(2, 2, vec![0; 12], Some(bad_smask)));
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 2 0 0 2 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        assert_eq!(
            read_stamp_size(pdf.as_slice(), pdf.len() as u64, 1, img_id).unwrap(),
            json!({"kind": "unsupported"})
        );
        assert!(read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024).is_err());
    }

    {
        let mut doc = Document::with_version("1.7");
        let matte_smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2_i64,
                "Height" => 2_i64,
                "BitsPerComponent" => 8_i64,
                "ColorSpace" => "DeviceGray",
                "Matte" => vec![1.into(), 1.into(), 1.into()],
            },
            vec![255, 128, 64, 0],
        ));
        let img_id = doc.add_object(sample_evb_image_stream(
            2,
            2,
            vec![0; 12],
            Some(matte_smask),
        ));
        let form_id = doc.add_object(build_form_drawing(
            "Im0",
            img_id,
            "q 2 0 0 2 0 0 cm /Im0 Do Q",
        ));
        let stamp_id = doc.add_object(build_evb_stamp_annot(form_id));
        wrap_single_page_pdf(&mut doc, vec![Object::Reference(stamp_id)], None, None);
        let pdf = save_pdf(&mut doc);
        let slice =
            read_stamp_slice(pdf.as_slice(), pdf.len() as u64, 1, img_id, 64 * 1024).unwrap();
        let slice_doc = load_stamp_slice(&slice);
        let out_mask = slice_doc.get_object((6, 0)).unwrap().as_stream().unwrap();
        assert_eq!(
            out_mask.dict.get(b"Matte").unwrap(),
            &Object::Array(vec![1.into(), 1.into(), 1.into()])
        );
    }
}
