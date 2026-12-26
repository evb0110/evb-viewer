//! Parity and edge-case tests comparing in-memory byte writers against the
//! typed `FileRequestRunner` file-backed writers on the same inputs.

use crate::{mask_trailer_ids, FileOperation, ReportedBytes, Result};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "evb-writer-parity-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_file(
    scratch: &Scratch,
    operation: FileOperation,
    input: &[u8],
    instructions: &str,
    source: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let output = scratch.0.join(format!("{operation:?}-output.pdf"));
    let _ = fs::remove_file(&output);
    let input = scratch.write("input.pdf", input);
    let other = source.map(|bytes| scratch.write("source.pdf", bytes));
    let sources = std::iter::once(input.as_path())
        .chain(other.as_deref())
        .collect::<Vec<_>>();
    if operation == FileOperation::ReplacePageImagesFile {
        let instructions = scratch.write("replace.json", instructions.as_bytes());
        let result = crate::test_requests::attached_instructions(
            operation,
            &input,
            &output,
            &instructions,
            "replacement",
            0,
        );
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    } else {
        crate::test_requests::execute(
            operation,
            &sources,
            Some(&output),
            0,
            &[],
            instructions.as_bytes(),
        )
        .unwrap();
    }
    fs::read(output).ok()
}

struct Reported {
    page_count: u32,
    data: Vec<u8>,
    report: serde_json::Value,
}

impl From<ReportedBytes> for Reported {
    fn from(value: ReportedBytes) -> Self {
        Self {
            page_count: value.page_count,
            data: value.data,
            report: serde_json::from_slice(&value.report).unwrap(),
        }
    }
}

fn run_bytes(
    operation: FileOperation,
    data: &[u8],
    instructions: &str,
    attachments: &[&[u8]],
) -> Result<ReportedBytes> {
    match operation {
        FileOperation::SplitPagesFile => crate::split_pages_bytes(data, instructions.as_bytes()),
        FileOperation::OverlayTextFile => {
            crate::overlay_text_bytes(data, attachments[0], instructions.as_bytes())
        }
        FileOperation::RecompressImagesFile => {
            crate::recompress_images_bytes(data, instructions.as_bytes())
        }
        FileOperation::ReplacePageImagesFile => {
            crate::replace_page_images_bytes(data, instructions.as_bytes(), attachments)
        }
        _ => Err(format!("Unsupported writer parity operation {operation:?}").into()),
    }
}

fn ocr_text_layer_bytes(base: &[u8], instructions: &str, page_layers: &[&[u8]]) -> Result<Vec<u8>> {
    let mut saved = base.to_vec();
    crate::ocr_text_layer_to_source(
        base,
        base.len() as u64,
        instructions.as_bytes(),
        |index| {
            page_layers
                .get(index)
                .map(|page| page.to_vec())
                .ok_or_else(|| {
                    "ocr-text-layer names an OCR page layer the request does not carry".into()
                })
        },
        |revision| {
            saved.extend_from_slice(revision);
            Ok(revision.to_vec())
        },
    )?;
    Ok(saved)
}

fn save(document: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// The public synthetic three-page catalog_probe.py source from review-b6h:
/// labels, destinations, a form, structure tags, Info and two OCGs.
fn catalog_source() -> Vec<u8> {
    let hex = include_str!("../../tests/fixtures/scan-cleanup-catalog.pdf.hex");
    let hex = hex.split_whitespace().collect::<String>();
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// The catalog source with searchable text on its first page, so an overlay
/// copies text as well as annotations.
fn catalog_source_with_text(base_font: &str) -> Vec<u8> {
    let mut document = Document::load_mem(&catalog_source()).unwrap();
    let page = *document.get_pages().get(&1).unwrap();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base_font,
        "Encoding" => "WinAnsiEncoding",
    });
    let text = document.add_object(Stream::new(
        dictionary! {},
        b"BT /EvbParityFont 12 Tf 20 60 Td (Source text) Tj ET".to_vec(),
    ));
    let mut resources = match document.get_dictionary(page).unwrap().get(b"Resources") {
        Ok(resources) => document
            .dereference(resources)
            .unwrap()
            .1
            .as_dict()
            .unwrap()
            .clone(),
        Err(_) => lopdf::Dictionary::new(),
    };
    resources.set("Font", dictionary! { "EvbParityFont" => font });
    let page = document.get_dictionary_mut(page).unwrap();
    page.set("Resources", resources);
    page.set("Contents", Object::Reference(text));
    save(&mut document)
}

fn split_instructions(order: [usize; 3], crop_width: u32, assembly: bool, stamp: bool) -> String {
    let mut value = serde_json::json!({"pages": order.iter().map(|index| serde_json::json!({
        "sourcePageIndex": index, "rotationQuarterTurns": 0,
        "outputs": [{"cropRect": {"x": 0, "y": 0, "width": crop_width, "height": 120},
            "contentTransform": {"scale": 1, "translateX": 0, "translateY": 0}}],
    })).collect::<Vec<_>>()});
    if assembly {
        value["catalog"] = "assembly".into();
    }
    if stamp {
        value["provenanceStampHex"] = "54455354".into();
    }
    value.to_string()
}

#[test]
fn split_pages_returns_the_file_the_file_writer_writes() {
    let scratch = Scratch::new("split");
    let source = catalog_source();
    for (crop_width, assembly, stamp, tags_removed) in [
        // Reordered pages keep no structure tree: the report says so.
        (200, false, false, true),
        (100, false, true, true),
        // An assembly never had the source's tags to keep.
        (200, true, true, false),
    ] {
        let instructions = split_instructions([2, 0, 1], crop_width, assembly, stamp);
        let desktop = run_file(
            &scratch,
            FileOperation::SplitPagesFile,
            &source,
            &instructions,
            None,
        )
        .unwrap();
        let in_memory: Reported =
            run_bytes(FileOperation::SplitPagesFile, &source, &instructions, &[])
                .unwrap()
                .into();
        assert!(
            mask_trailer_ids(&in_memory.data) == mask_trailer_ids(&desktop),
            "split-pages bytes differ: {instructions}"
        );
        assert_eq!(in_memory.page_count, 3);
        let expected = if tags_removed {
            serde_json::json!({"accessibilityTagsRemoved": true})
        } else {
            serde_json::json!({})
        };
        assert_eq!(in_memory.report, expected, "{instructions}");
        let tagged = Document::load_mem(&in_memory.data)
            .unwrap()
            .catalog()
            .unwrap()
            .has(b"StructTreeRoot");
        assert!(!tagged);
    }
}

/// A source clip reaches both writers identically: after the placement when
/// there is one, and around the page's own content.
#[test]
fn split_pages_with_a_source_clip_returns_the_file_the_file_writer_writes() {
    let scratch = Scratch::new("split-clip");
    let source = catalog_source();
    for (transform, prefix) in [
        (None, "q 20 0 160 120 re\nW\nn\n"),
        (
            Some(serde_json::json!({"scale": 2, "translateX": -40, "translateY": 0})),
            "q 2 0 0 2 -40 0 cm\n20 0 160 120 re\nW\nn\n",
        ),
    ] {
        let mut output = serde_json::json!({
            "cropRect": {"x": 0, "y": 0, "width": 200, "height": 120},
            "sourceClipRect": {"x": 20, "y": 0, "width": 160, "height": 120},
        });
        if let Some(transform) = transform {
            output["contentTransform"] = transform;
        }
        let instructions = serde_json::json!({"pages": [{
            "sourcePageIndex": 0, "rotationQuarterTurns": 0, "outputs": [output],
        }]})
        .to_string();
        let desktop = run_file(
            &scratch,
            FileOperation::SplitPagesFile,
            &source,
            &instructions,
            None,
        )
        .unwrap();
        let in_memory: Reported =
            run_bytes(FileOperation::SplitPagesFile, &source, &instructions, &[])
                .unwrap()
                .into();
        assert!(
            mask_trailer_ids(&in_memory.data) == mask_trailer_ids(&desktop),
            "split-pages bytes differ: {instructions}"
        );
        let content = String::from_utf8(first_page_content(&in_memory.data)).unwrap();
        assert!(
            content.starts_with(prefix) && content.trim_end().ends_with("\nQ"),
            "{instructions}: {content}"
        );
    }
}

#[test]
fn split_pages_keeps_tags_for_an_unchanged_page_order_and_says_nothing() {
    let scratch = Scratch::new("split-tags");
    let source = catalog_source();
    let instructions = split_instructions([0, 1, 2], 200, false, false);
    let desktop = run_file(
        &scratch,
        FileOperation::SplitPagesFile,
        &source,
        &instructions,
        None,
    )
    .unwrap();
    let in_memory: Reported = run_bytes(FileOperation::SplitPagesFile, &source, &instructions, &[])
        .unwrap()
        .into();
    assert!(mask_trailer_ids(&in_memory.data) == mask_trailer_ids(&desktop));
    assert_eq!(in_memory.report, serde_json::json!({}));
    assert!(Document::load_mem(&in_memory.data)
        .unwrap()
        .catalog()
        .unwrap()
        .has(b"StructTreeRoot"));
}

#[test]
fn overlay_text_returns_the_file_the_file_writer_writes() {
    let scratch = Scratch::new("overlay");
    // Stage a catalog without the source text so only the overlay can add it.
    let staged = run_bytes(
        FileOperation::SplitPagesFile,
        &catalog_source(),
        &split_instructions([0, 1, 2], 200, true, false),
        &[],
    )
    .unwrap()
    .data;
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    // Widthless Helvetica uses standard metrics. An unknown font still
    // leaves its glyphs off the output and reports the affected source page.
    for (base_font, stamp, text_kept) in [
        ("Helvetica", None, true),
        ("Helvetica", Some("54455354"), true),
        ("UnknownFont", None, false),
    ] {
        let source = catalog_source_with_text(base_font);
        let mut instructions = serde_json::json!({"pages": [
            {"sourcePageIndex": 0, "outputPageIndex": 0, "matrix": identity,
             "filterToOutputPage": true},
            {"sourcePageIndex": 1, "outputPageIndex": 1, "matrix": identity},
            {"sourcePageIndex": 2, "outputPageIndex": 2, "matrix": identity, "linkOnly": true},
        ]});
        if let Some(stamp) = stamp {
            instructions["provenanceStampHex"] = stamp.into();
        }
        let instructions = instructions.to_string();
        let desktop = run_file(
            &scratch,
            FileOperation::OverlayTextFile,
            &staged,
            &instructions,
            Some(&source),
        )
        .unwrap();
        let in_memory: Reported = run_bytes(
            FileOperation::OverlayTextFile,
            &staged,
            &instructions,
            &[&source],
        )
        .unwrap()
        .into();
        assert!(
            mask_trailer_ids(&in_memory.data) == mask_trailer_ids(&desktop),
            "overlay-text bytes differ: {instructions}"
        );
        assert_eq!(in_memory.page_count, 3);
        let mut expected_report = serde_json::json!({"accessibilityTagsRemoved": true});
        if !text_kept {
            expected_report["textOmittedSourcePages"] = serde_json::json!([1]);
        }
        assert_eq!(in_memory.report, expected_report, "{base_font}");
        let raw = String::from_utf8_lossy(&in_memory.data);
        assert!(raw.contains("EVBScanCleanup") == stamp.is_some());
        let overlaid = Document::load_mem(&in_memory.data).unwrap();
        let first_page = *overlaid.get_pages().get(&1).unwrap();
        let content = overlaid.get_page_content(first_page);
        assert_eq!(
            String::from_utf8_lossy(&content).contains("Source text"),
            text_kept,
            "{base_font}"
        );
    }
}

// A smooth color field with deterministic texture, compressible as a photo is.
fn photo_jpeg(width: u16, height: u16, quality: u8) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..u32::from(height) {
        for x in 0..u32::from(width) {
            let texture = ((x * 17 + y * 31 + x * y % 23) % 13) as u8;
            pixels.extend_from_slice(&[
                (30 + x * 160 / u32::from(width)) as u8 + texture,
                (40 + y * 150 / u32::from(height)) as u8 + texture,
                (50 + (x + y) * 120 / u32::from(width + height)) as u8 + texture,
            ]);
        }
    }
    evb_image_codecs::jpeg::encode_pixels_as_jpeg(
        &pixels,
        u32::from(width),
        u32::from(height),
        3,
        quality,
    )
    .unwrap()
    .0
}

fn jpeg_object(document: &mut Document, width: u16, height: u16, quality: u8) -> ObjectId {
    let mut stream = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => i64::from(width),
            "Height" => i64::from(height), "BitsPerComponent" => 8,
            "Filter" => "DCTDecode", "ColorSpace" => "DeviceRGB",
        },
        photo_jpeg(width, height, quality),
    );
    stream.allows_compression = false;
    document.add_object(stream)
}

/// One page per entry: its image under `/Im` and the content that draws it.
fn image_pdf(pages: &[(u16, u16, u8, &str)]) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::new();
    for &(width, height, quality, content) in pages {
        let image = jpeg_object(&mut document, width, height, quality);
        let contents =
            document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        kids.push(Object::Reference(document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font },
                "XObject" => dictionary! { "Im" => image },
            },
            "Contents" => contents,
        })));
    }
    document.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog);
    save(&mut document)
}

const SCAN: &str = "q 200 0 0 120 0 0 cm /Im Do Q\n";

/// What the file holds after an appending pass: its input followed by the
/// revision, or no file when the pass changed nothing.
fn appended(input: &[u8], revision: &[u8]) -> Option<Vec<u8>> {
    (!revision.is_empty()).then(|| [input, revision].concat())
}

#[test]
fn recompress_images_appends_the_revision_the_file_writer_appends() {
    let scratch = Scratch::new("recompress");
    let input = image_pdf(&[
        (800, 480, 95, SCAN),
        (
            120,
            72,
            60,
            "q 200 0 0 120 0 0 cm /Im Do Q BT /F1 9 Tf 10 10 Td (Photo) Tj ET\n",
        ),
    ]);
    let mut semantic = Document::load_mem(&input).unwrap();
    let page = semantic.get_pages()[&1];
    let contents = semantic.get_page_content(page);
    let layer = semantic.add_object(
        dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Hidden scan") },
    );
    let content = semantic.add_object(Stream::new(
        dictionary! {},
        [
            b"/Figure <</MCID 0>> BDC /OC /Hidden BDC\n".as_slice(),
            &contents,
            b"EMC EMC\n",
        ]
        .concat(),
    ));
    semantic
        .get_dictionary_mut(page)
        .unwrap()
        .set("Contents", content);
    semantic
        .get_dictionary_mut(page)
        .unwrap()
        .set("StructParents", 0);
    semantic
        .get_dictionary_mut(page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Properties", dictionary! { "Hidden" => layer });
    let root = semantic.new_object_id();
    let figure = semantic.add_object(dictionary! { "Type" => "StructElem", "S" => "Figure", "P" => root, "Pg" => page, "K" => 0 });
    let parent_tree = semantic
        .add_object(dictionary! { "Nums" => vec![0.into(), Object::Array(vec![figure.into()])] });
    semantic.set_object(root, dictionary! { "Type" => "StructTreeRoot", "K" => vec![Object::Reference(figure)], "ParentTree" => parent_tree });
    semantic.catalog_mut().unwrap().set("StructTreeRoot", root);
    semantic.catalog_mut().unwrap().set("OCProperties", dictionary! { "OCGs" => vec![Object::Reference(layer)], "D" => dictionary! { "OFF" => vec![Object::Reference(layer)] } });
    let input = save(&mut semantic);
    for (max_byte_ratio, changed) in [(0.9, true), (0.0001, false)] {
        let instructions = serde_json::json!({
            "targetDpi": 72, "quality": 70, "maxByteRatio": max_byte_ratio, "skipPages": [],
        })
        .to_string();
        let desktop = run_file(
            &scratch,
            FileOperation::RecompressImagesFile,
            &input,
            &instructions,
            None,
        );
        let in_memory: Reported = run_bytes(
            FileOperation::RecompressImagesFile,
            &input,
            &instructions,
            &[],
        )
        .unwrap()
        .into();
        assert_eq!(in_memory.page_count, 2);
        assert_eq!(!in_memory.data.is_empty(), changed);
        assert_eq!(
            appended(&input, &in_memory.data)
                .as_deref()
                .map(mask_trailer_ids),
            desktop.as_deref().map(mask_trailer_ids),
            "{instructions}"
        );
        assert_eq!(in_memory.report["format"], "evb-pdf-recompress-images");
        assert_eq!(
            in_memory.report["images"][0]["outcome"],
            if changed {
                "recompressed"
            } else {
                "not-smaller"
            }
        );
        assert_eq!(
            in_memory.report["pages"],
            if changed {
                serde_json::json!([1])
            } else {
                serde_json::json!([])
            }
        );
        if let Some(desktop) = desktop {
            let saved = Document::load_mem(&desktop).unwrap();
            assert_eq!(
                saved.get_page_content(page),
                semantic.get_page_content(page)
            );
            for id in [root, figure, parent_tree, layer] {
                assert_eq!(
                    saved.get_object(id).unwrap(),
                    semantic.get_object(id).unwrap()
                );
            }
            assert_eq!(
                saved.catalog().unwrap().get(b"OCProperties").unwrap(),
                semantic.catalog().unwrap().get(b"OCProperties").unwrap()
            );
        }
    }
}

#[test]
fn recompress_images_leaves_jpegs_without_usable_dimensions_alone() {
    for width in [Some(Object::Integer(4_294_967_296)), None] {
        let mut document = Document::load_mem(&image_pdf(&[(800, 480, 95, SCAN)])).unwrap();
        let image = document
            .objects
            .values_mut()
            .find_map(|object| {
                object
                    .as_stream_mut()
                    .ok()
                    .filter(|stream| stream.dict.has(b"Width"))
            })
            .unwrap();
        match width.clone() {
            Some(width) => image.dict.set("Width", width),
            None => {
                image.dict.remove(b"Width");
            }
        }
        let input = save(&mut document);
        let instructions = r#"{"targetDpi":150,"quality":75,"maxByteRatio":1,"skipPages":[]}"#;
        let in_memory: Reported = run_bytes(
            FileOperation::RecompressImagesFile,
            &input,
            instructions,
            &[],
        )
        .unwrap()
        .into();
        assert!(in_memory.data.is_empty(), "{width:?}");
        // An image without /Width is not a candidate at all; one that no u32 holds is unsupported.
        let outcome = &in_memory.report["images"][0]["outcome"];
        assert!(
            if width.is_some() {
                outcome == "unsupported"
            } else {
                outcome.is_null()
            },
            "{width:?}: {outcome}"
        );
    }
}

#[test]
fn pdf_numbers_saturate_what_f32_cannot_carry() {
    for (value, expected) in [
        (1e44, f32::MAX),
        (-1e44, f32::MIN),
        (f64::INFINITY, f32::MAX),
        (f64::NAN, 0.0),
    ] {
        assert_eq!(
            crate::page_geometry::number_object(value),
            Object::Real(expected),
            "{value}"
        );
    }
}

#[test]
fn replace_page_images_appends_the_revision_the_file_writer_appends() {
    let scratch = Scratch::new("replace");
    let input = image_pdf(&[
        (
            800,
            480,
            95,
            &format!("BT /F1 9 Tf 3 Tr 10 10 Td (Scan) Tj ET {SCAN}"),
        ),
        (800, 480, 95, &format!("{SCAN}0 0 10 10 re f\n")),
    ]);
    let replacements = [
        image_pdf(&[(1, 1, 50, SCAN)]),
        image_pdf(&[(200, 120, 40, SCAN)]),
    ];
    let paths = replacements
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            scratch
                .write(&format!("replacement-{index}.pdf"), bytes)
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    let instructions = |replacement: [serde_json::Value; 2]| {
        serde_json::json!({"maxByteRatio": 0.9, "pages": [
            {"pageNumber": 1, "replacement": replacement[0], "replacementPageNumber": 1},
            {"pageNumber": 2, "replacement": replacement[1], "replacementPageNumber": 1},
        ]})
        .to_string()
    };
    let desktop = run_file(
        &scratch,
        FileOperation::ReplacePageImagesFile,
        &input,
        &instructions([paths[1].clone().into(), paths[0].clone().into()]),
        None,
    );
    let in_memory: Reported = run_bytes(
        FileOperation::ReplacePageImagesFile,
        &input,
        &instructions([1.into(), 0.into()]),
        &[&replacements[0], &replacements[1]],
    )
    .unwrap()
    .into();
    assert_eq!(in_memory.page_count, 2);
    assert!(!in_memory.data.is_empty());
    assert_eq!(
        appended(&input, &in_memory.data)
            .as_deref()
            .map(mask_trailer_ids),
        desktop.as_deref().map(mask_trailer_ids)
    );
    let outcomes = in_memory.report["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|page| page["outcome"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(outcomes, ["replaced", "visible-drawing"]);
    Document::load_mem(&desktop.unwrap()).unwrap();
}

#[test]
fn file_writers_reject_missing_or_extra_sources() {
    let scratch = Scratch::new("sources");
    let source = scratch.write("source.pdf", &catalog_source());
    let split = split_instructions([0, 1, 2], 200, false, false);
    let error = crate::test_requests::execute(
        FileOperation::SplitPagesFile,
        &[&source, &source],
        None,
        0,
        &[],
        split.as_bytes(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("one source"), "{error}");

    let overlay = r#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0,1,0,0]}]}"#;
    let error = crate::test_requests::execute(
        FileOperation::OverlayTextFile,
        &[&source],
        None,
        0,
        &[],
        overlay.as_bytes(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("target and original sources"), "{error}");

    let replace = r#"{"maxByteRatio":0.9,"pages":[{"pageNumber":1,"replacement":1,"replacementPageNumber":1}]}"#;
    let error = crate::test_requests::execute(
        FileOperation::ReplacePageImagesFile,
        &[&source, &source],
        None,
        0,
        &[],
        replace.as_bytes(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("does not carry"), "{error}");
}

#[test]
fn writers_validate_instructions_before_writing() {
    let source = catalog_source();
    for (operation, instructions, attachments, expected) in [
        (
            FileOperation::SplitPagesFile,
            r#"{"pages":[]}"#,
            0,
            "at least one",
        ),
        (
            FileOperation::RecompressImagesFile,
            r#"{"targetDpi":10,"quality":70,"maxByteRatio":0.9}"#,
            0,
            "targetDpi",
        ),
        (
            FileOperation::ReplacePageImagesFile,
            r#"{"maxByteRatio":2,"pages":[]}"#,
            0,
            "maxByteRatio",
        ),
        (
            FileOperation::OverlayTextFile,
            r#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[0,0,0,0,0,0]}]}"#,
            1,
            "invertible",
        ),
        // Finite numbers no PDF real can carry fail validation, not the writer.
        (
            FileOperation::OverlayTextFile,
            r#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0,1,1e40,0]}]}"#,
            1,
            "instruction range",
        ),
        (
            FileOperation::SplitPagesFile,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":1e40,"height":120}}]}]}"#,
            0,
            "cropRect",
        ),
        (
            FileOperation::SplitPagesFile,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":1e40,"translateY":0}}]}]}"#,
            0,
            "contentTransform",
        ),
        (
            FileOperation::SplitPagesFile,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"sourceClipRect":{"x":0,"y":0,"width":1e40,"height":120}}]}]}"#,
            0,
            "positive dimensions",
        ),
    ] {
        let attached: Vec<&[u8]> = vec![&source; attachments];
        let error = run_bytes(operation, &source, instructions, &attached)
            .err()
            .expect("invalid instructions must fail")
            .to_string();
        assert!(error.contains(expected), "{operation:?}: {error}");
    }
}

const WORDS: &str = "BT /F1 9 Tf 10 10 Td (Words) Tj ET\n";
const OCR_PAGE_ONE: &str = r#"{"pages":[{"pageNumber":1,"source":0}]}"#;

/// `image_pdf`'s single page with another MediaBox.
fn with_media_box(bytes: &[u8], media_box: [f64; 4]) -> Vec<u8> {
    let mut document = Document::load_mem(bytes).unwrap();
    let page = *document.get_pages().get(&1).unwrap();
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("MediaBox", media_box.map(Object::from).to_vec());
    save(&mut document)
}

/// The error a writer request ends with, which it must end with.
fn refused(
    operation: FileOperation,
    data: &[u8],
    instructions: &str,
    attachments: &[&[u8]],
) -> String {
    let result: Result<()> = if operation == FileOperation::OcrTextLayer {
        ocr_text_layer_bytes(data, instructions, attachments).map(|_| ())
    } else {
        run_bytes(operation, data, instructions, attachments).map(|_| ())
    };
    match result {
        Ok(()) => panic!("operation {operation:?} succeeded: {instructions}"),
        Err(error) => error.to_string(),
    }
}

fn first_page_content(bytes: &[u8]) -> Vec<u8> {
    let document = Document::load_mem(bytes).unwrap();
    document.get_page_content(*document.get_pages().get(&1).unwrap())
}

/// A structured page layer holding `word`, or none, on a 100 x 100 raster.
fn page_layer(word: Option<&str>) -> Vec<u8> {
    let blocks = word.map_or_else(Vec::new, |word| {
        vec![
            serde_json::json!({"lines": [{"bbox": [10, 40, 60, 52], "direction": "ltr", "words": [
                {"text": word, "bbox": [10, 40, 60, 52], "direction": "ltr", "spaceAfter": true},
            ]}]}),
        ]
    });
    serde_json::to_vec(
        &serde_json::json!({"rasterWidthPx": 100, "rasterHeightPx": 100, "blocks": blocks}),
    )
    .unwrap()
}

fn evb_layer_text(bytes: &[u8]) -> Option<String> {
    let report: serde_json::Value = serde_json::from_slice(
        &crate::ocr_text_visibility_from_source(bytes, bytes.len() as u64, &[1], true).unwrap(),
    )
    .unwrap();
    report["pages"][0]["evbOcrLines"][0]["text"]
        .as_str()
        .map(str::to_string)
}

#[test]
fn ocr_text_layer_without_recognized_text_leaves_the_page_painting_as_it_did() {
    let blank = image_pdf(&[(1, 1, 50, "")]);
    let mut bare = Document::load_mem(&blank).unwrap();
    let page = *bare.get_pages().get(&1).unwrap();
    bare.get_dictionary_mut(page).unwrap().remove(b"Contents");
    let mut layered = Document::load_mem(&blank).unwrap();
    let streams = ["0 0 10 10 re f\n", "1 0 0 rg 5 5 10 10 re f\n"].map(|content| {
        Object::Reference(layered.add_object(Stream::new(dictionary! {}, content.into())))
    });
    let page = *layered.get_pages().get(&1).unwrap();
    layered
        .get_dictionary_mut(page)
        .unwrap()
        .set("Contents", streams.to_vec());
    // A page without contents, and one whose two streams paint in order.
    for target in [save(&mut bare), save(&mut layered)] {
        let saved = ocr_text_layer_bytes(&target, OCR_PAGE_ONE, &[&page_layer(None)]).unwrap();
        assert_eq!(first_page_content(&saved), first_page_content(&target));
    }
}

#[test]
fn ocr_text_layer_without_recognized_text_keeps_the_earlier_layer() {
    let scanned = image_pdf(&[(1, 1, 50, SCAN)]);
    let first =
        ocr_text_layer_bytes(&scanned, OCR_PAGE_ONE, &[&page_layer(Some("Words"))]).unwrap();
    let layered = first_page_content(&first);
    assert_eq!(evb_layer_text(&first).as_deref(), Some("Words"));
    // A reading without words is not a reading.
    let rerun = ocr_text_layer_bytes(&first, OCR_PAGE_ONE, &[&page_layer(None)]).unwrap();
    assert_eq!(first_page_content(&rerun), layered);
    // A reading with words replaces the earlier layer.
    let replaced =
        ocr_text_layer_bytes(&first, OCR_PAGE_ONE, &[&page_layer(Some("Fresh"))]).unwrap();
    assert_eq!(evb_layer_text(&replaced).as_deref(), Some("Fresh"));
    assert_eq!(
        Document::load_mem(&replaced)
            .unwrap()
            .get_page_contents(
                *Document::load_mem(&replaced)
                    .unwrap()
                    .get_pages()
                    .get(&1)
                    .unwrap()
            )
            .len(),
        Document::load_mem(&first)
            .unwrap()
            .get_page_contents(
                *Document::load_mem(&first)
                    .unwrap()
                    .get_pages()
                    .get(&1)
                    .unwrap()
            )
            .len(),
        "the earlier layer is replaced, not stacked"
    );
}

#[test]
fn writers_refuse_inline_images_whose_size_no_parser_can_hold() {
    let replacement = image_pdf(&[(1, 1, 50, SCAN)]);
    let plain = image_pdf(&[(800, 480, 95, SCAN)]);
    for width in ["-1", "2147483647"] {
        let image = format!("BI /W {width} /H 1 /BPC 8 /CS /RGB ID x EI\n");
        let input = image_pdf(&[(800, 480, 95, &format!("{SCAN}{image}"))]);
        let source_with_image = image_pdf(&[(1, 1, 50, &format!("{WORDS}{image}"))]);
        let words_layer = page_layer(Some("Words"));
        for (operation, data, instructions, attachment) in [
            (
                FileOperation::RecompressImagesFile,
                &input,
                r#"{"targetDpi":72,"quality":70,"maxByteRatio":0.9,"skipPages":[]}"#,
                None,
            ),
            (
                FileOperation::ReplacePageImagesFile,
                &input,
                r#"{"maxByteRatio":0.9,"pages":[{"pageNumber":1,"replacement":0,"replacementPageNumber":1}]}"#,
                Some(&replacement),
            ),
            (
                FileOperation::OcrTextLayer,
                &input,
                OCR_PAGE_ONE,
                Some(&words_layer),
            ),
        ] {
            let attachments: Vec<&[u8]> = attachment.into_iter().map(Vec::as_slice).collect();
            let error = refused(operation, data, instructions, &attachments);
            assert!(
                error.contains("inline image"),
                "{operation:?} /W {width}: {error}"
            );
        }
        // The overlay leaves out the text of such a page, so that the others get theirs.
        let instructions =
            r#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0,1,0,0]}]}"#;
        let overlaid = run_bytes(
            FileOperation::OverlayTextFile,
            &plain,
            instructions,
            &[&source_with_image],
        )
        .unwrap();
        let content = first_page_content(&overlaid.data);
        let content = String::from_utf8_lossy(&content);
        assert!(
            !content.contains("Words") && !content.contains("BI "),
            "{content}"
        );
    }
}

#[test]
fn writers_refuse_placements_their_written_numbers_make_singular() {
    let words = image_pdf(&[(1, 1, 50, WORDS)]);
    let target = with_media_box(&image_pdf(&[(1, 1, 50, "")]), [0.0, 0.0, 100.0, 100.0]);
    let catalog = catalog_source();
    // Invertible, but singular once its entries are written as f32 reals.
    let mut singular: serde_json::Value =
        serde_json::from_slice(&page_layer(Some("Words"))).unwrap();
    singular["preprocessInverse"] = serde_json::json!([1, 1, 1, 1.000_000_01, 0, 0]);
    let singular = serde_json::to_vec(&singular).unwrap();
    for (operation, data, instructions, attachments) in [
        (
            FileOperation::OcrTextLayer,
            &target,
            OCR_PAGE_ONE,
            vec![singular.as_slice()],
        ),
        // Rounded to integers: 1 1 1 1.
        (
            FileOperation::OverlayTextFile,
            &target,
            r#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,1,1,1.00000001,0,0]}]}"#,
            vec![words.as_slice()],
        ),
        // A scale no f32 holds above zero.
        (
            FileOperation::SplitPagesFile,
            &catalog,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1e-300,"translateX":0,"translateY":0}}]}]}"#,
            vec![],
        ),
    ] {
        let error = refused(operation, data, instructions, &attachments);
        assert!(error.contains("placement"), "{operation:?}: {error}");
    }
}

#[test]
fn replace_page_images_refuses_a_replacement_box_no_pdf_real_can_scale_to() {
    let input = image_pdf(&[(800, 480, 95, SCAN)]);
    let replacement = with_media_box(&image_pdf(&[(1, 1, 50, SCAN)]), [0.0, 0.0, 1e-38, 1e-38]);
    let error = refused(
        FileOperation::ReplacePageImagesFile,
        &input,
        r#"{"maxByteRatio":0.9,"pages":[{"pageNumber":1,"replacement":0,"replacementPageNumber":1}]}"#,
        &[&replacement],
    );
    assert!(error.contains("placement"), "{error}");
}

#[test]
fn semantic_replacement_skips_return_an_empty_revision_on_both_paths() {
    for (prefix, outcome) in [
        (
            "/Figure <</MCID 0 /ActualText (Figure)>> BDC",
            "tagged-content",
        ),
        ("/OC /Hidden BDC", "optional-content"),
    ] {
        let scratch = Scratch::new(outcome);
        let input = image_pdf(&[(800, 480, 95, &format!("{prefix}\n{SCAN}\nEMC\n"))]);
        let replacement = image_pdf(&[(1, 1, 50, SCAN)]);
        let path = scratch.write("replacement.pdf", &replacement);
        let desktop = run_file(
            &scratch,
            FileOperation::ReplacePageImagesFile,
            &input,
            &serde_json::json!({"maxByteRatio": 0.9, "pages": [{"pageNumber": 1, "replacement": path, "replacementPageNumber": 1}]}).to_string(),
            None,
        );
        let in_memory: Reported = run_bytes(
            FileOperation::ReplacePageImagesFile,
            &input,
            r#"{"maxByteRatio":0.9,"pages":[{"pageNumber":1,"replacement":0,"replacementPageNumber":1}]}"#,
            &[&replacement],
        )
        .unwrap()
        .into();
        assert!(desktop.is_none());
        assert!(in_memory.data.is_empty());
        assert_eq!(in_memory.report["pages"][0]["outcome"], outcome);
    }
}

#[test]
fn classify_page_images_from_source_matches_replace_page_images_outcomes() {
    let input = image_pdf(&[
        (
            800,
            480,
            95,
            &format!("BT /F1 9 Tf 3 Tr 10 10 Td (Scan) Tj ET {SCAN}"),
        ),
        (800, 480, 95, &format!("{SCAN}0 0 10 10 re f\n")),
        (800, 480, 95, "BT /F1 9 Tf 10 10 Td (Visible) Tj ET\n"),
    ]);
    let all: serde_json::Value = serde_json::from_slice(
        &crate::classify_page_images_from_source(input.as_slice(), input.len() as u64, &[])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(all["format"], "evb-pdf-classify-page-images");
    assert_eq!(all["pageCount"], 3);
    assert_eq!(
        all["pages"],
        serde_json::json!([
            {"pageNumber": 1, "outcome": "eligible", "sourceDpi": 288.0, "directRecompressEligible": true},
            {"pageNumber": 2, "outcome": "visible-drawing", "sourceDpi": null, "directRecompressEligible": false},
            {"pageNumber": 3, "outcome": "visible-text", "sourceDpi": null, "directRecompressEligible": false},
        ])
    );

    let subset: serde_json::Value = serde_json::from_slice(
        &crate::classify_page_images_from_source(input.as_slice(), input.len() as u64, &[3, 1])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(subset["pageCount"], 3);
    assert_eq!(
        subset["pages"],
        serde_json::json!([
            {"pageNumber": 3, "outcome": "visible-text", "sourceDpi": null, "directRecompressEligible": false},
            {"pageNumber": 1, "outcome": "eligible", "sourceDpi": 288.0, "directRecompressEligible": true},
        ])
    );

    assert!(
        crate::classify_page_images_from_source(input.as_slice(), input.len() as u64, &[0])
            .is_err()
    );
    assert!(
        crate::classify_page_images_from_source(input.as_slice(), input.len() as u64, &[1, 1])
            .is_err()
    );
}
