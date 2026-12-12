use super::external_tool;
use super::requests::{self, Op};

use jpeg_encoder::{ColorType, Encoder, QuantizationTableType, SamplingFactor};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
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
            "evb-recompress-images-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// A smooth color field with low-amplitude, deterministic texture. Unlike white
// noise, it has the spatial redundancy of a photo at normal JPEG qualities.
fn photo_jpeg(width: u16, height: u16, quality: u8, neutral: bool, cmyk: bool) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..u32::from(height) {
        for x in 0..u32::from(width) {
            let texture = ((x * 17 + y * 31 + x * y % 23) % 13) as u8;
            let r = (30 + x * 160 / u32::from(width)) as u8 + texture;
            let g = if neutral {
                r
            } else {
                (40 + y * 150 / u32::from(height)) as u8 + texture
            };
            let b = if neutral {
                r
            } else {
                (50 + (x + y) * 120 / (u32::from(width) + u32::from(height))) as u8 + texture
            };
            pixels.extend_from_slice(&[r, g, b]);
            if cmyk {
                pixels.push(15);
            }
        }
    }
    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, quality)
        .encode(
            &pixels,
            width,
            height,
            if cmyk {
                ColorType::Cmyk
            } else {
                ColorType::Rgb
            },
        )
        .unwrap();
    bytes
}

fn compact_photo_jpeg(width: u16, height: u16, quality: u8) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..u32::from(height) {
        for x in 0..u32::from(width) {
            let texture = ((x * 17 + y * 31 + x * y % 23) % 13) as u8;
            let r = (30 + x * 160 / u32::from(width)) as u8 + texture;
            let g = (40 + y * 150 / u32::from(height)) as u8 + texture;
            let b = (50 + (x + y) * 120 / (u32::from(width) + u32::from(height))) as u8 + texture;
            pixels.extend_from_slice(&[r, g, b]);
        }
    }
    let mut bytes = Vec::new();
    let mut encoder = Encoder::new(&mut bytes, quality);
    encoder.set_quantization_tables(
        QuantizationTableType::ImageMagick,
        QuantizationTableType::ImageMagick,
    );
    encoder.set_optimized_huffman_tables(true);
    encoder.set_sampling_factor(SamplingFactor::R_4_2_0);
    encoder
        .encode(&pixels, width, height, ColorType::Rgb)
        .unwrap();
    bytes
}

struct Pdf {
    document: Document,
    pages: ObjectId,
    font: ObjectId,
    page_ids: Vec<ObjectId>,
}

impl Pdf {
    fn new() -> Self {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        Self {
            document,
            pages,
            font,
            page_ids: Vec::new(),
        }
    }

    fn image(
        &mut self,
        width: u16,
        height: u16,
        quality: u8,
        neutral: bool,
        cmyk: bool,
    ) -> ObjectId {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => i64::from(width),
                "Height" => i64::from(height), "BitsPerComponent" => 8,
                "Filter" => "DCTDecode", "ColorSpace" => if cmyk { "DeviceCMYK" } else { "DeviceRGB" },
            },
            photo_jpeg(width, height, quality, neutral, cmyk),
        );
        stream.allows_compression = false;
        self.document.add_object(stream)
    }

    fn page(&mut self, xobjects: lopdf::Dictionary, draw: &str) -> ObjectId {
        let content = format!(
            "{draw}\nBT /F1 16 Tf 40 730 Td (Typeset photo book: searchable text.) Tj ET\n"
        );
        let contents = self
            .document
            .add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page = self.document.add_object(dictionary! {
            "Type" => "Page", "Parent" => self.pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => self.font }, "XObject" => xobjects },
            "Contents" => contents,
        });
        self.page_ids.push(page);
        page
    }

    fn save(&mut self, path: &Path) {
        self.document.set_object(
            self.pages,
            dictionary! {
                "Type" => "Pages", "Count" => self.page_ids.len() as i64,
                "Kids" => self.page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            },
        );
        let catalog = self
            .document
            .add_object(dictionary! { "Type" => "Catalog", "Pages" => self.pages });
        self.document.trailer.set("Root", catalog);
        self.document.save(path).unwrap();
    }
}

fn run(scratch: &Scratch, skip_pages: &[u32]) -> Value {
    fs::write(
        scratch.path("instructions.json"),
        serde_json::to_vec(&json!({
            "targetDpi": 200, "quality": 82, "maxByteRatio": 0.98, "skipPages": skip_pages,
        }))
        .unwrap(),
    )
    .unwrap();
    let output = requests::run(
        Op::RecompressImagesFile,
        &[scratch.path("source.pdf").as_ref()],
        Some(scratch.path("output.pdf").as_ref()),
        0,
        &[],
        &requests::payload(scratch.path("instructions.json")),
    );
    assert!(output.is_ok(), "{}", String::from_utf8_lossy(&output.error));
    let report: Value = serde_json::from_slice(&output.data).unwrap();
    assert_eq!(report["format"], "evb-pdf-recompress-images");
    report
}

fn image_report(report: &Value, image: ObjectId, outcome: &str) -> Value {
    let row = report["images"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["objectNumber"] == image.0)
        .expect("image in CLI report");
    assert_eq!(row["outcome"], outcome, "{report}");
    row.clone()
}

fn stream(document: &Document, id: ObjectId) -> &Stream {
    document.get_object(id).unwrap().as_stream().unwrap()
}

fn assert_stream_kept(before: &Document, after: &Document, id: ObjectId) {
    let before = stream(before, id);
    let after = stream(after, id);
    assert_eq!(after.dict, before.dict);
    assert!(
        after.content == before.content,
        "stream {id:?} bytes changed"
    );
}

fn assert_dimensions(document: &Document, image: ObjectId, width: i64, height: i64) {
    let image = stream(document, image);
    assert_eq!(image.dict.get(b"Width").unwrap().as_i64().unwrap(), width);
    assert_eq!(image.dict.get(b"Height").unwrap().as_i64().unwrap(), height);
}

#[test]
fn typeset_page_downsamples_photo_and_keeps_text_page_identity_and_link() {
    let scratch = Scratch::new("typeset");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let page = pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    let link = pdf.document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link",
        "Rect" => vec![40.into(), 720.into(), 320.into(), 750.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.org/book") },
    });
    pdf.document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![Object::Reference(link)]);
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run(&scratch, &[]);

    assert_eq!(report["pages"], json!([1]));
    let row = image_report(&report, image, "recompressed");
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_dimensions(&after, image, 400, 300);
    assert!(stream(&after, image).content.len() < stream(&before, image).content.len());
    assert_eq!(row["sourceBytes"], stream(&before, image).content.len());
    assert_eq!(
        row["recompressedBytes"],
        stream(&after, image).content.len()
    );
    assert_eq!(after.get_pages(), before.get_pages());
    assert_eq!(
        after.get_dictionary(page).unwrap(),
        before.get_dictionary(page).unwrap()
    );
    assert_eq!(
        after.get_object(link).unwrap(),
        before.get_object(link).unwrap()
    );
    assert_eq!(
        after.extract_text(&[1]).unwrap(),
        before.extract_text(&[1]).unwrap()
    );
    assert!(after
        .extract_text(&[1])
        .unwrap()
        .contains("Typeset photo book: searchable text."));
    // The CLI appends an incremental revision. Compare the live image bytes;
    // the app's final qpdf rewrite removes superseded streams (covered in E2E).
    assert!(fs::read(scratch.path("output.pdf"))
        .unwrap()
        .starts_with(&fs::read(scratch.path("source.pdf")).unwrap()));
}

#[test]
fn near_target_low_quality_photo_is_not_replaced_by_a_larger_encoding() {
    let scratch = Scratch::new("not-smaller");
    let mut pdf = Pdf::new();
    let mut image_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 420,
            "Height" => 280,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        compact_photo_jpeg(420, 280, 40),
    );
    image_stream.allows_compression = false;
    let image = pdf.document.add_object(image_stream);
    pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 96 40 500 cm /Photo Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));
    let original = fs::read(scratch.path("source.pdf")).unwrap();

    let report = run(&scratch, &[]);

    let row = image_report(&report, image, "not-smaller");
    assert!(row["recompressedBytes"].as_u64().unwrap() > row["sourceBytes"].as_u64().unwrap());
    assert_eq!(report["pages"], json!([]));
    assert!(!scratch.path("output.pdf").exists());
    assert_eq!(fs::read(scratch.path("source.pdf")).unwrap(), original);
}

#[test]
fn shared_photo_uses_the_largest_placement_across_pages() {
    let scratch = Scratch::new("shared");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.page(
        dictionary! { "Photo" => image },
        "q 216 0 0 162 40 500 cm /Photo Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, image, "recompressed");
    assert_eq!(report["pages"], json!([1, 2]));
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_dimensions(&output, image, 600, 450);
    assert_eq!(
        output.get_pages().values().copied().collect::<Vec<_>>(),
        pdf.page_ids
    );
}

#[test]
fn user_unit_page_sizes_the_photo_by_its_physical_placement() {
    // 144x108 units at UserUnit 5 is 10x7.5 inches: at 200 dpi the 1200x900
    // photo is already below the target and keeps every pixel.
    let scratch = Scratch::new("user-unit");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let page = pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.document
        .get_dictionary_mut(page)
        .unwrap()
        .set("UserUnit", 5);
    pdf.save(&scratch.path("source.pdf"));

    run(&scratch, &[]);

    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_dimensions(&output, image, 1200, 900);
}

#[test]
fn dangling_user_unit_reference_falls_back_to_one_unit() {
    let scratch = Scratch::new("user-unit-dangling");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let page = pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.document
        .get_dictionary_mut(page)
        .unwrap()
        .set("UserUnit", Object::Reference((999, 0)));
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, image, "recompressed");
    assert_eq!(report["pages"], json!([1]));
}

#[test]
fn form_matrix_contributes_to_the_photos_drawn_size() {
    let scratch = Scratch::new("form");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let form = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Matrix" => vec![2.into(), 0.into(), 0.into(), 3.into(), 0.into(), 0.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => image } },
        },
        b"q 72 0 0 36 0 0 cm /Photo Do Q\n".to_vec(),
    ));
    pdf.page(
        dictionary! { "Panel" => form },
        "q 1 0 0 1 40 400 cm /Panel Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, image, "recompressed");
    assert_eq!(report["pages"], json!([1]));
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_dimensions(&output, image, 400, 300);
    assert_stream_kept(&pdf.document, &output, form);
}

#[test]
fn form_without_resources_draws_from_the_resources_of_its_page() {
    let scratch = Scratch::new("form-inherits");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let form = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Matrix" => vec![2.into(), 0.into(), 0.into(), 3.into(), 0.into(), 0.into()],
        },
        b"q 72 0 0 36 0 0 cm /Photo Do Q\n".to_vec(),
    ));
    pdf.page(
        dictionary! { "Panel" => form, "Photo" => image },
        "q 1 0 0 1 40 400 cm /Panel Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, image, "recompressed");
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_dimensions(&output, image, 400, 300);
}

#[test]
fn photo_on_page_with_oversized_aggregate_content_keeps_its_bytes() {
    let scratch = Scratch::new("aggregate-content");
    let mut pdf = Pdf::new();
    let pinned = pdf.image(1200, 900, 96, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);
    pdf.page(
        dictionary! { "Photo" => pinned, "Other" => eligible },
        "q 144 0 0 108 40 500 cm /Photo Do Q q 144 0 0 108 220 500 cm /Other Do Q",
    );
    let page = pdf.page(dictionary! { "Photo" => pinned }, "");
    // Two individually legal streams exceed the 64 MiB page budget together.
    let mut part = Stream::new(dictionary! {}, vec![b' '; 32 * 1024 * 1024 + 1]);
    part.compress().unwrap();
    let first = pdf.document.add_object(part.clone());
    let second = pdf.document.add_object(part);
    pdf.document.get_dictionary_mut(page).unwrap().set(
        "Contents",
        vec![Object::Reference(first), Object::Reference(second)],
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);
    image_report(&report, eligible, "recompressed");
    assert!(
        report["images"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["objectNumber"] != pinned.0),
        "{report}"
    );
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&pdf.document, &output, pinned);
    assert_dimensions(&output, eligible, 400, 300);
}

#[test]
fn photo_inside_a_form_that_cannot_be_read_keeps_its_bytes() {
    let scratch = Scratch::new("form-unread");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let inner = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => image } },
        },
        b"q 600 0 0 450 0 0 cm /Photo Do Q\n".to_vec(),
    ));
    // A form whose placement cannot be read: what it draws may be any size.
    let outer = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Matrix" => vec!["a".into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Inner" => inner } },
        },
        b"/Inner Do\n".to_vec(),
    ));
    pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.page(dictionary! { "Outer" => outer }, "/Outer Do");
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    assert!(
        report["images"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["objectNumber"] != image.0),
        "{report}"
    );
    assert!(!scratch.path("output.pdf").exists());
}

fn assert_pinned(scratch: &Scratch, report: &Value, image: ObjectId) {
    assert!(
        report["images"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["objectNumber"] != image.0),
        "{report}"
    );
    assert!(!scratch.path("output.pdf").exists());
}

fn form_drawing_photo(pdf: &mut Pdf, image: ObjectId, extra: lopdf::Dictionary) -> ObjectId {
    let mut dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => image } },
    };
    dict.extend(&extra);
    pdf.document.add_object(Stream::new(
        dict,
        b"q 600 0 0 450 0 0 cm /Photo Do Q\n".to_vec(),
    ))
}

#[test]
fn photo_an_annotation_appearance_also_draws_keeps_its_bytes() {
    let scratch = Scratch::new("annotation");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let appearance = form_drawing_photo(&mut pdf, image, dictionary! {});
    let annotation = pdf.document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 600.into(), 450.into()],
        "AP" => dictionary! { "N" => appearance },
    });
    let page = pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![Object::Reference(annotation)]);
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    assert_pinned(&scratch, &report, image);
}

#[test]
fn photo_a_tiling_pattern_also_draws_keeps_its_bytes() {
    let scratch = Scratch::new("pattern");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, false, false);
    let pattern = form_drawing_photo(
        &mut pdf,
        image,
        dictionary! {
            "Type" => "Pattern", "PatternType" => 1, "PaintType" => 1, "TilingType" => 1,
            "XStep" => 612, "YStep" => 792,
        },
    );
    let page = pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    let resources = pdf
        .document
        .get_dictionary_mut(page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap();
    resources.set("Pattern", dictionary! { "P1" => pattern });
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    assert_pinned(&scratch, &report, image);
}

#[test]
fn photo_drawn_only_on_a_skipped_page_keeps_its_bytes() {
    let scratch = Scratch::new("skipped");
    let mut pdf = Pdf::new();
    let skipped = pdf.image(1200, 900, 96, false, false);
    let optimized = pdf.image(1200, 900, 96, false, false);
    pdf.page(
        dictionary! { "Photo" => skipped },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.page(
        dictionary! { "Photo" => optimized },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[1]);

    assert_eq!(report["images"].as_array().unwrap().len(), 1);
    image_report(&report, optimized, "recompressed");
    assert_eq!(report["pages"], json!([2]));
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&pdf.document, &output, skipped);
    assert_dimensions(&output, optimized, 400, 300);
}

fn unsupported_keeps_bytes(label: &str, modify: impl FnOnce(&mut Pdf, ObjectId), cmyk: bool) {
    let scratch = Scratch::new(label);
    let mut pdf = Pdf::new();
    let unsupported = pdf.image(1200, 900, 96, false, cmyk);
    modify(&mut pdf, unsupported);
    // An eligible neighbor forces an output, allowing a byte-for-byte check of
    // the unsupported image in the saved revision, not just a report assertion.
    let eligible = pdf.image(1200, 900, 96, false, false);
    pdf.page(
        dictionary! { "Photo" => unsupported, "Other" => eligible },
        "q 144 0 0 108 40 500 cm /Photo Do Q\nq 144 0 0 108 220 500 cm /Other Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, unsupported, "unsupported");
    image_report(&report, eligible, "recompressed");
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&pdf.document, &output, unsupported);
    assert_dimensions(&output, eligible, 400, 300);
}

#[test]
fn soft_mask_with_matte_keeps_the_original_image() {
    unsupported_keeps_bytes(
        "matte",
        |pdf, image| {
            let mask = pdf.document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image", "Width" => 1200, "Height" => 900,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                    "Matte" => vec![1.into(), 1.into(), 1.into()],
                },
                vec![255; 1200 * 900],
            ));
            pdf.document
                .get_object_mut(image)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("SMask", mask);
        },
        false,
    );
}

#[test]
fn decode_array_keeps_the_original_image() {
    unsupported_keeps_bytes(
        "decode",
        |pdf, image| {
            pdf.document
                .get_object_mut(image)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set(
                    "Decode",
                    vec![1.into(), 0.into(), 1.into(), 0.into(), 1.into(), 0.into()],
                );
        },
        false,
    );
}

#[test]
fn gray_color_space_over_a_color_jpeg_keeps_the_original_image() {
    unsupported_keeps_bytes(
        "gray-over-color",
        |pdf, image| {
            pdf.document
                .get_object_mut(image)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("ColorSpace", "DeviceGray");
        },
        false,
    );
}

#[test]
fn cmyk_jpeg_keeps_the_original_image() {
    unsupported_keeps_bytes("cmyk", |_, _| {}, true);
}

#[test]
fn four_component_jpeg_keeps_the_original_image_even_with_an_rgb_dictionary() {
    unsupported_keeps_bytes(
        "cmyk-as-rgb",
        |pdf, image| {
            // Use an eligible dictionary so the actual four-component JPEG is
            // examined, rather than rejected just because /DeviceCMYK is unsupported.
            pdf.document
                .get_object_mut(image)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("ColorSpace", "DeviceRGB");
        },
        true,
    );
}

#[test]
fn gray_icc_photo_keeps_its_color_space() {
    let scratch = Scratch::new("gray-icc");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, true, false);
    let pixels: Vec<u8> = (0..1200 * 900)
        .map(|i| ((i * 17 + i / 1200) % 256) as u8)
        .collect();
    let mut jpeg = Vec::new();
    Encoder::new(&mut jpeg, 96)
        .encode(&pixels, 1200, 900, ColorType::Luma)
        .unwrap();
    let profile_bytes =
        include_bytes!("../../../pdf-image-combine/tests/fixtures/gray-gamma18.icc");
    let profile = pdf.document.add_object(Stream::new(
        dictionary! { "N" => 1, "Alternate" => "DeviceGray" },
        profile_bytes.to_vec(),
    ));
    let image_stream = pdf
        .document
        .get_object_mut(image)
        .unwrap()
        .as_stream_mut()
        .unwrap();
    image_stream.set_content(jpeg);
    image_stream.dict.set(
        "ColorSpace",
        vec![
            Object::Name(b"ICCBased".to_vec()),
            Object::Reference(profile),
        ],
    );
    pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));
    let report = run(&scratch, &[]);
    image_report(&report, image, "recompressed");
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    let space = stream(&output, image)
        .dict
        .get(b"ColorSpace")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(space[0].as_name().unwrap(), b"ICCBased");
    let stored = output
        .get_object(space[1].as_reference().unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(stored.dict.get(b"N").unwrap().as_i64().unwrap(), 1);
    assert_eq!(stored.content, profile_bytes);
}

#[test]
fn neutral_icc_rgb_photo_keeps_its_original_components() {
    let scratch = Scratch::new("icc-gray");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 900, 96, true, false);
    let profile = pdf.document.add_object(Stream::new(
        dictionary! { "N" => 3, "Alternate" => "DeviceRGB" },
        vec![],
    ));
    pdf.document
        .get_object_mut(image)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict
        .set(
            "ColorSpace",
            vec![
                Object::Name(b"ICCBased".to_vec()),
                Object::Reference(profile),
            ],
        );
    pdf.page(
        dictionary! { "Photo" => image },
        "q 144 0 0 108 40 500 cm /Photo Do Q",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run(&scratch, &[]);

    image_report(&report, image, "unsupported");
    let source = Document::load(scratch.path("source.pdf")).unwrap();
    assert!(!scratch.path("output.pdf").exists());
    assert_eq!(
        stream(&source, image)
            .dict
            .get(b"ColorSpace")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_name()
            .unwrap(),
        b"ICCBased"
    );
}

#[test]
fn jpeg_fallback_preserves_figure_parent_tree_and_default_off_layer_bindings() {
    let scratch = Scratch::new("semantic-fallback");
    let mut pdf = Pdf::new();
    let image = pdf.image(1200, 800, 98, false, false);
    let draw =
        "/Figure <</MCID 0>> BDC /OC /Hidden BDC q 500 0 0 330 30 400 cm /Photo Do Q EMC EMC";
    let page = pdf.page(dictionary! { "Photo" => image }, draw);
    pdf.save(&scratch.path("source.pdf"));
    let document = &mut pdf.document;
    let layer = document.add_object(
        dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Hidden photo") },
    );
    document
        .get_object_mut(image)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict
        .set("OC", layer);
    document
        .get_object_mut(image)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict
        .set("StructParent", 1);
    let root = document.new_object_id();
    let image_reference =
        document.add_object(dictionary! { "Type" => "OBJR", "Obj" => image, "Pg" => page });
    let figure = document.add_object(dictionary! { "Type" => "StructElem", "S" => "Figure", "P" => root, "Pg" => page, "K" => vec![0.into(), Object::Reference(image_reference)], "Alt" => Object::string_literal("Photo") });
    let parent_tree = document
        .add_object(dictionary! { "Nums" => vec![0.into(), Object::Array(vec![figure.into()]), 1.into(), figure.into()] });
    document.set_object(root, dictionary! { "Type" => "StructTreeRoot", "K" => vec![Object::Reference(figure)], "ParentTree" => parent_tree });
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("StructParents", 0);
    document
        .get_dictionary_mut(page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Properties", dictionary! { "Hidden" => layer });
    document.catalog_mut().unwrap().set("StructTreeRoot", root);
    document.catalog_mut().unwrap().set("OCProperties", dictionary! { "OCGs" => vec![Object::Reference(layer)], "D" => dictionary! { "OFF" => vec![Object::Reference(layer)] } });
    document.save(scratch.path("source.pdf")).unwrap();
    let before = Document::load(scratch.path("source.pdf")).unwrap();
    let report = run(&scratch, &[]);
    image_report(&report, image, "recompressed");
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert!(fs::metadata(scratch.path("output.pdf")).unwrap().len() > 0);
    assert_eq!(after.get_page_content(page), before.get_page_content(page));
    for key in [b"StructTreeRoot".as_slice(), b"OCProperties".as_slice()] {
        assert_eq!(
            after.catalog().unwrap().get(key).unwrap(),
            before.catalog().unwrap().get(key).unwrap()
        );
    }
    for id in [root, parent_tree, figure, image_reference, layer] {
        assert_eq!(
            after.get_object(id).unwrap(),
            before.get_object(id).unwrap()
        );
    }
    for key in [b"OC".as_slice(), b"StructParent".as_slice()] {
        assert_eq!(
            stream(&after, image).dict.get(key).unwrap(),
            stream(&before, image).dict.get(key).unwrap()
        );
    }
    assert_eq!(
        after
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap(),
        before
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
    );
}

fn run_with(
    scratch: &Scratch,
    input_name: &str,
    output_name: &str,
    target_dpi: f64,
    quality: u8,
    max_byte_ratio: f64,
    skip_pages: &[u32],
) -> Value {
    fs::write(
        scratch.path("instructions.json"),
        serde_json::to_vec(&json!({
            "targetDpi": target_dpi,
            "quality": quality,
            "maxByteRatio": max_byte_ratio,
            "skipPages": skip_pages,
        }))
        .unwrap(),
    )
    .unwrap();
    let output = requests::run(
        Op::RecompressImagesFile,
        &[scratch.path(input_name).as_ref()],
        Some(scratch.path(output_name).as_ref()),
        0,
        &[],
        &requests::payload(scratch.path("instructions.json")),
    );
    assert!(output.is_ok(), "{}", String::from_utf8_lossy(&output.error));
    let report: Value = serde_json::from_slice(&output.data).unwrap();
    assert_eq!(report["format"], "evb-pdf-recompress-images");
    report
}

fn pdftoppm_page_pixels(pdf: &Path, page: u32) -> Vec<u8> {
    let page_str = page.to_string();
    let rendered = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args(["-r", "72", "-f", &page_str, "-l", &page_str, "-singlefile"])
    .arg(pdf)
    .output()
    .unwrap();
    assert!(
        rendered.status.success(),
        "pdftoppm failed: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let mut header = rendered.stdout.splitn(4, |byte| *byte == b'\n');
    assert_eq!(header.next().unwrap(), b"P6");
    header.next().unwrap();
    assert_eq!(header.next().unwrap(), b"255");
    header.next().unwrap().to_vec()
}

#[derive(Debug)]
struct PdfImageRow {
    page: u32,
    width: u32,
    height: u32,
    color: String,
    components: u32,
    object_number: u32,
}

fn pdfimages_list(pdf: &Path) -> Vec<PdfImageRow> {
    let output = Command::new(external_tool::tool_path(
        "PDFIMAGES_PATH",
        "poppler",
        "pdfimages",
    ))
    .arg("-list")
    .arg(pdf)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "pdfimages failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .skip(2)
        .filter_map(|line| {
            let cols: Vec<_> = line.split_whitespace().collect();
            if cols.len() < 12 {
                return None;
            }
            Some(PdfImageRow {
                page: cols[0].parse().ok()?,
                width: cols[3].parse().ok()?,
                height: cols[4].parse().ok()?,
                color: cols[5].to_string(),
                components: cols[6].parse().ok()?,
                object_number: cols[10].parse().ok()?,
            })
        })
        .collect()
}

fn cal_rgb_gamma4() -> Object {
    Object::Array(vec![
        Object::Name(b"CalRGB".to_vec()),
        Object::Dictionary(dictionary! {
            "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
            "Gamma" => vec![4.into(), 4.into(), 4.into()],
            "Matrix" => vec![
                0.4124.into(), 0.2126.into(), 0.0193.into(),
                0.3576.into(), 0.7152.into(), 0.1192.into(),
                0.1805.into(), 0.0722.into(), 0.9505.into(),
            ],
        }),
    ])
}

fn cal_gray_gamma4() -> Object {
    Object::Array(vec![
        Object::Name(b"CalGray".to_vec()),
        Object::Dictionary(dictionary! {
            "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
            "Gamma" => 4,
        }),
    ])
}

fn add_page_with_box(
    pdf: &mut Pdf,
    size: i64,
    resources: lopdf::Dictionary,
    draw: &str,
) -> ObjectId {
    let contents = pdf
        .document
        .add_object(Stream::new(dictionary! {}, draw.as_bytes().to_vec()));
    let page = pdf.document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pdf.pages,
        "MediaBox" => vec![0.into(), 0.into(), size.into(), size.into()],
        "Resources" => resources,
        "Contents" => contents,
    });
    pdf.page_ids.push(page);
    page
}

fn count_unique_rgb_colors(pixels: &[u8]) -> usize {
    let mut colors = std::collections::HashSet::new();
    for px in pixels.chunks_exact(3) {
        colors.insert([px[0], px[1], px[2]]);
    }
    colors.len()
}

#[test]
fn shared_image_keeps_skipped_page_resolution_when_other_page_is_smaller() {
    // Mirrors shared-jpeg.pdf (L-12): page 1 draws the shared 512x512 JPEG at
    // 72x72 pt while skipped page 2 draws the same object at 720x720 pt.
    let scratch = Scratch::new("l12-shared-skip");
    let mut pdf = Pdf::new();
    let shared = pdf.image(512, 512, 95, false, false);
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared } },
        "q 72 0 0 72 0 0 cm /Scan Do Q\n",
    );
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared } },
        "q 720 0 0 720 0 0 cm /Scan Do Q\n",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[2]);

    image_report(&report, shared, "recompressed");
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    // Skipped page 2's 720 pt placement requires all 512x512 pixels; must not
    // be crushed down to 72x72 for page 1.
    assert_dimensions(&after, shared, 512, 512);

    let rows = pdfimages_list(&scratch.path("output.pdf"));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].page, 1);
    assert_eq!(rows[1].page, 2);
    for row in &rows {
        assert_eq!(row.object_number, shared.0);
        assert_eq!((row.width, row.height), (512, 512));
    }

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(before_p2.len(), after_p2.len());
    // Verify high-resolution detail is preserved rather than collapsed to a 72px blur.
    let before_colors = count_unique_rgb_colors(&before_p2);
    let after_colors = count_unique_rgb_colors(&after_p2);
    assert!(
        after_colors * 2 >= before_colors,
        "expected preserved color detail on page 2 (before={before_colors}, after={after_colors})"
    );
}

#[test]
fn shared_image_pinned_by_retained_annotation_appearance_on_skipped_page() {
    // Mirrors shared-jpeg-retained-ap.pdf (L-12): page 2 is replaced by
    // replace-page-images (so recompress-images runs with skipPages: [2]),
    // while page 2's retained Stamp annotation appearance still draws the
    // shared 512x512 JPEG at 720x720 pt.
    let scratch = Scratch::new("l12-retained-ap");

    let mut replacement_pdf = Pdf::new();
    let white = replacement_pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![0xFF],
    ));
    add_page_with_box(
        &mut replacement_pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => white } },
        "q 800 0 0 800 0 0 cm /Scan Do Q\n",
    );
    replacement_pdf.save(&scratch.path("replacement.pdf"));

    let mut pdf = Pdf::new();
    let shared = pdf.image(512, 512, 95, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);
    let paper = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 220,
            "Height" => 220,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![0xFF; 220 * 220],
    ));
    let appearance = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 720.into(), 720.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Scan" => shared } },
        },
        b"q 720 0 0 720 0 0 cm /Scan Do Q\n".to_vec(),
    ));
    let stamp = pdf.document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 720.into(), 720.into()],
        "AP" => dictionary! { "N" => appearance },
    });
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared, "Eligible" => eligible } },
        "q 72 0 0 72 0 0 cm /Scan Do Q\nq 144 0 0 108 100 0 cm /Eligible Do Q\n",
    );
    let page2 = add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Paper" => paper } },
        "q 800 0 0 800 0 0 cm /Paper Do Q\n",
    );
    pdf.document
        .get_dictionary_mut(page2)
        .unwrap()
        .set("Annots", vec![Object::Reference(stamp)]);
    pdf.save(&scratch.path("source.pdf"));

    // Step 1: replace page 2 with replacement.pdf.
    fs::write(
        scratch.path("replace.json"),
        serde_json::to_vec(&json!({
            "maxByteRatio": 1.0,
            "pages": [{
                "pageNumber": 2,
                "replacement": scratch.path("replacement.pdf"),
                "replacementPageNumber": 1,
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let replace_out = requests::attached_instructions(
        Op::ReplacePageImagesFile,
        scratch.path("source.pdf").as_ref(),
        scratch.path("replaced.pdf").as_ref(),
        scratch.path("replace.json").as_ref(),
        "replacement",
        0,
    );
    assert!(
        replace_out.is_ok(),
        "{}",
        String::from_utf8_lossy(&replace_out.error)
    );
    let before_recompress = Document::load(scratch.path("replaced.pdf")).unwrap();

    // Step 2: recompress with skipPages: [2].
    let report = run_with(&scratch, "replaced.pdf", "output.pdf", 72.0, 75, 0.9, &[2]);

    image_report(&report, eligible, "recompressed");
    assert!(
        report["images"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["objectNumber"] != shared.0),
        "shared image used by skipped page annotation appearance must be pinned: {report}"
    );
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before_recompress, &after, shared);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("replaced.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "retained stamp on page 2 must be pixel-identical"
    );
}

#[test]
fn skip_only_image_control_is_byte_identical_and_pixel_identical() {
    let scratch = Scratch::new("l12-skip-only-control");
    let mut pdf = Pdf::new();
    let skip_only = pdf.image(512, 512, 95, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "SkipOnly" => skip_only } },
        "q 72 0 0 72 0 0 cm /SkipOnly Do Q\n",
    );
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Eligible" => eligible } },
        "q 144 0 0 108 40 40 cm /Eligible Do Q\n",
    );
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run_with(&scratch, "source.pdf", "output.pdf", 200.0, 82, 0.98, &[1]);

    assert_eq!(report["images"].as_array().unwrap().len(), 1);
    image_report(&report, eligible, "recompressed");
    assert_eq!(report["pages"], json!([2]));
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, skip_only);

    let rows = pdfimages_list(&scratch.path("output.pdf"));
    let skip_row = rows
        .iter()
        .find(|row| row.object_number == skip_only.0)
        .expect("skip-only image present");
    assert_eq!((skip_row.width, skip_row.height), (512, 512));

    let before_p1 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 1);
    let after_p1 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 1);
    assert_eq!(before_p1, after_p1, "skipped page must be pixel-identical");
}

#[test]
fn refused_replacement_control_keeps_original_shared_image_bytes_and_pixels() {
    // Low-quality (q40) shared JPEG: page 1 draws it small (72x72), skipped
    // page 2 draws it large (720x720). Because page 2's usage constraint keeps
    // target size at 512x512, recompressing q40 -> q82 is larger (`not-smaller`)
    // and replacement is refused, preserving the exact original stream and pixels.
    let scratch = Scratch::new("l12-refusal-control");
    let mut pdf = Pdf::new();
    let mut shared_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 512,
            "Height" => 512,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        compact_photo_jpeg(512, 512, 40),
    );
    shared_stream.allows_compression = false;
    let shared_low_q = pdf.document.add_object(shared_stream);
    let eligible = pdf.image(1200, 900, 96, false, false);
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared_low_q, "Eligible" => eligible } },
        "q 72 0 0 72 0 0 cm /Scan Do Q\nq 144 0 0 108 100 0 cm /Eligible Do Q\n",
    );
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared_low_q } },
        "q 720 0 0 720 0 0 cm /Scan Do Q\n",
    );
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 82, 0.98, &[2]);

    image_report(&report, shared_low_q, "not-smaller");
    image_report(&report, eligible, "recompressed");
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, shared_low_q);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "refused replacement must keep page 2 pixel-identical"
    );
}

#[test]
fn photo_inside_tiling_pattern_of_annotation_appearance_is_pinned() {
    // Mirrors pattern-in-appearance.pdf (L-13): page 2's stamp appearance fills
    // a tiling pattern whose cell draws the shared 512x512 JPEG at 720x720 pt.
    let scratch = Scratch::new("l13-pattern-in-ap");
    let mut pdf = Pdf::new();
    let shared = pdf.image(512, 512, 95, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);
    let pattern = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "Pattern",
            "PatternType" => 1,
            "PaintType" => 1,
            "TilingType" => 1,
            "BBox" => vec![0.into(), 0.into(), 720.into(), 720.into()],
            "XStep" => 720,
            "YStep" => 720,
            "Resources" => dictionary! { "XObject" => dictionary! { "Scan" => shared } },
        },
        b"q 720 0 0 720 0 0 cm /Scan Do Q\n".to_vec(),
    ));
    let form = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 720.into(), 720.into()],
            "Resources" => dictionary! { "Pattern" => dictionary! { "P" => pattern } },
        },
        b"/Pattern cs /P scn 0 0 720 720 re f\n".to_vec(),
    ));
    let stamp = pdf.document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 720.into(), 720.into()],
        "AP" => dictionary! { "N" => form },
    });
    add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "XObject" => dictionary! { "Scan" => shared, "Eligible" => eligible } },
        "q 72 0 0 72 0 0 cm /Scan Do Q\nq 144 0 0 108 100 0 cm /Eligible Do Q\n",
    );
    let page2 = add_page_with_box(&mut pdf, 800, dictionary! {}, "");
    pdf.document
        .get_dictionary_mut(page2)
        .unwrap()
        .set("Annots", vec![Object::Reference(stamp)]);
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[]);

    image_report(&report, eligible, "recompressed");
    assert!(
        report["images"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["objectNumber"] != shared.0),
        "tiling-pattern image inside appearance must be pinned: {report}"
    );
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, shared);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "pattern-in-appearance page 2 must be pixel-identical"
    );
}

#[test]
fn photo_inside_type3_font_charprocs_is_pinned() {
    // L-13 Type 3 font CharProcs control: covers both a Type 3 font inside an
    // annotation appearance (with own /Resources) and a Type 3 font on a page
    // without own /Resources (inheriting page /Resources /XObject).
    let scratch = Scratch::new("l13-type3-charprocs");
    let mut pdf = Pdf::new();
    let img_in_ap = pdf.image(512, 512, 95, false, false);
    let img_inherited = pdf.image(512, 512, 95, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);

    let char_proc_ap = pdf.document.add_object(Stream::new(
        dictionary! {},
        b"1000 0 d0 q 1000 0 0 1000 0 0 cm /Glyph Do Q\n".to_vec(),
    ));
    let t3_ap = pdf.document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 1000.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => dictionary! { "A" => char_proc_ap },
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![65.into(), Object::Name(b"A".to_vec())],
        },
        "FirstChar" => 65,
        "LastChar" => 65,
        "Widths" => vec![1000.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Glyph" => img_in_ap } },
    });
    let ap_form = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "T3" => t3_ap } },
        },
        b"BT /T3 300 Tf 0 0 Td (A) Tj ET\n".to_vec(),
    ));
    let stamp = pdf.document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 300.into(), 300.into()],
        "AP" => dictionary! { "N" => ap_form },
    });

    // Type 3 font on page 2 with NO own /Resources: CharProc draws /Inherited
    // from page 2's /Resources /XObject (ISO 32000-1 §9.6.5).
    let char_proc_inherited = pdf.document.add_object(Stream::new(
        dictionary! {},
        b"1000 0 d0 q 1000 0 0 1000 0 0 cm /Inherited Do Q\n".to_vec(),
    ));
    let t3_inherited = pdf.document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 1000.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => dictionary! { "A" => char_proc_inherited },
        "Encoding" => dictionary! {
            "Type" => "Encoding",
            "Differences" => vec![65.into(), Object::Name(b"A".to_vec())],
        },
        "FirstChar" => 65,
        "LastChar" => 65,
        "Widths" => vec![1000.into()],
    });

    add_page_with_box(
        &mut pdf,
        800,
        dictionary! {
            "XObject" => dictionary! {
                "ApImg" => img_in_ap,
                "InhImg" => img_inherited,
                "Eligible" => eligible,
            },
        },
        "q 72 0 0 72 0 0 cm /ApImg Do Q\nq 72 0 0 72 80 0 cm /InhImg Do Q\nq 144 0 0 108 160 0 cm /Eligible Do Q\n",
    );
    let page2 = add_page_with_box(
        &mut pdf,
        800,
        dictionary! {
            "Font" => dictionary! { "T3Inh" => t3_inherited },
            "XObject" => dictionary! { "Inherited" => img_inherited },
        },
        "BT /T3Inh 300 Tf 350 0 Td (A) Tj ET\n",
    );
    pdf.document
        .get_dictionary_mut(page2)
        .unwrap()
        .set("Annots", vec![Object::Reference(stamp)]);
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[]);

    image_report(&report, eligible, "recompressed");
    for pinned_id in [img_in_ap, img_inherited] {
        assert!(
            report["images"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["objectNumber"] != pinned_id.0),
            "Type 3 CharProcs image {pinned_id:?} must be pinned: {report}"
        );
    }
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, img_in_ap);
    assert_stream_kept(&before, &after, img_inherited);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "Type 3 CharProcs page 2 must be pixel-identical"
    );
}

#[test]
fn photo_inside_extgstate_soft_mask_form_is_pinned() {
    // L-13 ExtGState /SMask /G control: covers both an ExtGState soft-mask Form
    // inside an annotation appearance and one referenced from page resources
    // via an indirect /SMask dictionary.
    let scratch = Scratch::new("l13-extgstate-smask");
    let mut pdf = Pdf::new();
    let img_ap_mask = pdf.image(512, 512, 95, false, false);
    let img_page_mask = pdf.image(512, 512, 95, false, false);
    let eligible = pdf.image(1200, 900, 96, false, false);

    let make_group_form = |pdf: &mut Pdf, image: ObjectId| {
        pdf.document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
                "Group" => dictionary! { "Type" => "Group", "S" => "Transparency", "CS" => "DeviceRGB" },
                "Resources" => dictionary! { "XObject" => dictionary! { "MaskImg" => image } },
            },
            b"q 300 0 0 300 0 0 cm /MaskImg Do Q\n".to_vec(),
        ))
    };

    let ap_group = make_group_form(&mut pdf, img_ap_mask);
    let ap_gs = pdf.document.add_object(dictionary! {
        "Type" => "ExtGState",
        "SMask" => dictionary! { "Type" => "Mask", "S" => "Luminosity", "G" => ap_group },
    });
    let ap_form = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            "Resources" => dictionary! { "ExtGState" => dictionary! { "GS" => ap_gs } },
        },
        b"q /GS gs 0.2 0.4 0.8 rg 0 0 300 300 re f Q\n".to_vec(),
    ));
    let stamp = pdf.document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![0.into(), 0.into(), 300.into(), 300.into()],
        "AP" => dictionary! { "N" => ap_form },
    });

    let page_group = make_group_form(&mut pdf, img_page_mask);
    let indirect_smask = pdf.document.add_object(dictionary! {
        "Type" => "Mask",
        "S" => "Luminosity",
        "G" => page_group,
    });
    let page_gs = pdf.document.add_object(dictionary! {
        "Type" => "ExtGState",
        "SMask" => indirect_smask,
    });

    add_page_with_box(
        &mut pdf,
        800,
        dictionary! {
            "XObject" => dictionary! {
                "ApMask" => img_ap_mask,
                "PageMask" => img_page_mask,
                "Eligible" => eligible,
            },
        },
        "q 72 0 0 72 0 0 cm /ApMask Do Q\nq 72 0 0 72 80 0 cm /PageMask Do Q\nq 144 0 0 108 160 0 cm /Eligible Do Q\n",
    );
    let page2 = add_page_with_box(
        &mut pdf,
        800,
        dictionary! { "ExtGState" => dictionary! { "GS" => page_gs } },
        "q 1 0 0 1 350 0 cm /GS gs 0.8 0.3 0.2 rg 0 0 300 300 re f Q\n",
    );
    pdf.document
        .get_dictionary_mut(page2)
        .unwrap()
        .set("Annots", vec![Object::Reference(stamp)]);
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[]);

    image_report(&report, eligible, "recompressed");
    for pinned_id in [img_ap_mask, img_page_mask] {
        assert!(
            report["images"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["objectNumber"] != pinned_id.0),
            "ExtGState soft-mask Form image {pinned_id:?} must be pinned: {report}"
        );
    }
    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, img_ap_mask);
    assert_stream_kept(&before, &after, img_page_mask);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "ExtGState soft-mask page 2 must be pixel-identical"
    );
}

#[test]
fn neutral_rgb_jpeg_under_default_rgb_keeps_rgb_encoding_and_pixels() {
    // Mirrors jpeg-default-rgb.pdf (L-44): neutral 512x512 /DeviceRGB JPEG on a
    // page with /ColorSpace << /DefaultRGB [/CalRGB << /Gamma [4 4 4] ... >>] >>.
    // Must never switch to /DeviceGray or pair a 1-component JPEG with /DeviceRGB.
    let scratch = Scratch::new("l44-default-rgb");
    let mut pdf = Pdf::new();
    let neutral_rgb = pdf.image(512, 512, 95, true, false);
    add_page_with_box(
        &mut pdf,
        200,
        dictionary! {
            "XObject" => dictionary! { "Scan" => neutral_rgb },
            "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb_gamma4() },
        },
        "q 200 0 0 200 0 0 cm /Scan Do Q\n",
    );
    pdf.save(&scratch.path("source.pdf"));

    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[]);

    image_report(&report, neutral_rgb, "unsupported");
    assert_eq!(report["pages"], json!([]));
    assert!(!scratch.path("output.pdf").exists());

    // Also verify when an eligible neighbor forces an output PDF to be written:
    // the neutral /DefaultRGB image stays 3-component /DeviceRGB and page 1's
    // CalRGB-rendered pixels are completely unchanged.
    let scratch2 = Scratch::new("l44-default-rgb-with-output");
    let mut pdf2 = Pdf::new();
    let neutral_rgb2 = pdf2.image(512, 512, 95, true, false);
    let color_rgb = pdf2.image(512, 512, 95, false, false);
    add_page_with_box(
        &mut pdf2,
        200,
        dictionary! {
            "XObject" => dictionary! { "Scan" => neutral_rgb2 },
            "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb_gamma4() },
        },
        "q 200 0 0 200 0 0 cm /Scan Do Q\n",
    );
    add_page_with_box(
        &mut pdf2,
        200,
        dictionary! {
            "XObject" => dictionary! { "Color" => color_rgb },
            "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb_gamma4() },
        },
        "q 200 0 0 200 0 0 cm /Color Do Q\n",
    );
    pdf2.save(&scratch2.path("source.pdf"));
    let before2 = Document::load(scratch2.path("source.pdf")).unwrap();

    let report2 = run_with(&scratch2, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[]);

    image_report(&report2, neutral_rgb2, "unsupported");
    // Non-neutral RGB under /DefaultRGB still recompresses as 3-component /DeviceRGB.
    image_report(&report2, color_rgb, "recompressed");

    let after2 = Document::load(scratch2.path("output.pdf")).unwrap();
    assert_stream_kept(&before2, &after2, neutral_rgb2);
    assert_eq!(
        stream(&after2, neutral_rgb2)
            .dict
            .get(b"ColorSpace")
            .unwrap()
            .as_name()
            .unwrap(),
        b"DeviceRGB"
    );
    assert_eq!(
        stream(&after2, color_rgb)
            .dict
            .get(b"ColorSpace")
            .unwrap()
            .as_name()
            .unwrap(),
        b"DeviceRGB"
    );

    let rows = pdfimages_list(&scratch2.path("output.pdf"));
    for row in &rows {
        assert_eq!(
            row.color, "rgb",
            "never pair 1-component JPEG with /DeviceRGB"
        );
        assert_eq!(row.components, 3);
    }

    let before_p1 = pdftoppm_page_pixels(&scratch2.path("source.pdf"), 1);
    let after_p1 = pdftoppm_page_pixels(&scratch2.path("output.pdf"), 1);
    assert_eq!(
        before_p1, after_p1,
        "DefaultRGB neutral JPEG pixels must be unchanged by recompression"
    );
}

#[test]
fn neutral_rgb_jpeg_under_form_default_rgb_or_default_gray_keeps_rgb_encoding() {
    // L-44 multi-context control:
    // 1. Neutral RGB shared between plain page 1 and a Form with /DefaultRGB on
    //    skipped page 2 must keep its 3-component RGB encoding.
    // 2. Neutral RGB on a page with /DefaultGray must not be switched to
    //    /DeviceGray (which would activate /DefaultGray and shift its colors).
    let scratch = Scratch::new("l44-form-and-default-gray");
    let mut pdf = Pdf::new();
    let shared_form_rgb = pdf.image(512, 512, 95, true, false);
    let under_default_gray = pdf.image(512, 512, 95, true, false);
    let eligible = pdf.image(1200, 900, 96, false, false);

    let form_with_default_rgb = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Scan" => shared_form_rgb },
                "ColorSpace" => dictionary! { "DefaultRGB" => cal_rgb_gamma4() },
            },
        },
        b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
    ));

    add_page_with_box(
        &mut pdf,
        400,
        dictionary! {
            "XObject" => dictionary! {
                "Shared" => shared_form_rgb,
                "Eligible" => eligible,
            },
        },
        "q 72 0 0 72 0 0 cm /Shared Do Q\nq 144 0 0 108 100 0 cm /Eligible Do Q\n",
    );
    add_page_with_box(
        &mut pdf,
        200,
        dictionary! { "XObject" => dictionary! { "Fm" => form_with_default_rgb } },
        "/Fm Do\n",
    );
    add_page_with_box(
        &mut pdf,
        200,
        dictionary! {
            "XObject" => dictionary! { "GrayCtx" => under_default_gray },
            "ColorSpace" => dictionary! { "DefaultGray" => cal_gray_gamma4() },
        },
        "q 200 0 0 200 0 0 cm /GrayCtx Do Q\n",
    );
    pdf.save(&scratch.path("source.pdf"));
    let before = Document::load(scratch.path("source.pdf")).unwrap();

    // Skip page 2 so we also verify DefaultRGB propagates from skipped pages.
    let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 75, 0.9, &[2]);

    image_report(&report, shared_form_rgb, "unsupported");
    image_report(&report, under_default_gray, "unsupported");
    image_report(&report, eligible, "recompressed");

    let after = Document::load(scratch.path("output.pdf")).unwrap();
    assert_stream_kept(&before, &after, shared_form_rgb);
    assert_stream_kept(&before, &after, under_default_gray);

    let before_p2 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 2);
    let after_p2 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 2);
    assert_eq!(
        before_p2, after_p2,
        "Form /DefaultRGB page must be pixel-identical"
    );

    let before_p3 = pdftoppm_page_pixels(&scratch.path("source.pdf"), 3);
    let after_p3 = pdftoppm_page_pixels(&scratch.path("output.pdf"), 3);
    assert_eq!(
        before_p3, after_p3,
        "/DefaultGray page must be pixel-identical"
    );
}

#[test]
fn image_scale_downscales_72_dpi_scan_and_rejects_out_of_range() {
    let scratch = Scratch::new("image-scale-72dpi");
    let mut pdf = Pdf::new();
    // 400x400 pixels drawn on a 400x400 pt box => 72 DPI (1 pt per pixel).
    let img = pdf.image(400, 400, 92, false, false);
    add_page_with_box(
        &mut pdf,
        400,
        dictionary! { "XObject" => dictionary! { "Im0" => img } },
        "q 400 0 0 400 0 0 cm /Im0 Do Q\n",
    );
    let source = scratch.path("source.pdf");
    let output = scratch.path("output.pdf");
    pdf.save(&source);

    // Even though targetDpi=300 is above 72 DPI, imageScale=0.5 shrinks 400x400 -> 200x200.
    let instructions_path = scratch.path("scale.json");
    fs::write(
        &instructions_path,
        serde_json::to_vec(&json!({
            "targetDpi": 300.0,
            "imageScale": 0.5,
            "quality": 72,
            "maxByteRatio": 0.9,
        }))
        .unwrap(),
    )
    .unwrap();
    let run = requests::run(
        Op::RecompressImagesFile,
        &[&source],
        Some(&output),
        0,
        &[],
        &requests::payload(&instructions_path),
    );
    assert!(
        run.is_ok(),
        "recompress-images failed: {}",
        String::from_utf8_lossy(&run.error)
    );
    let report: Value = serde_json::from_slice(&run.data).unwrap();
    image_report(&report, img, "recompressed");

    let after = Document::load(&output).unwrap();
    let stream = after.get_object(img).unwrap().as_stream().unwrap();
    assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 200);
    assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 200);

    // Out-of-range imageScale values are rejected cleanly.
    for bad in [0.1, 1.5] {
        let bad_path = scratch.path("bad-scale.json");
        fs::write(
            &bad_path,
            serde_json::to_vec(&json!({
                "imageScale": bad,
                "maxByteRatio": 0.9,
            }))
            .unwrap(),
        )
        .unwrap();
        let bad_run = requests::run(
            Op::RecompressImagesFile,
            &[&source],
            Some(scratch.path("bad-out.pdf").as_ref()),
            0,
            &[],
            &requests::payload(&bad_path),
        );
        assert!(!bad_run.is_ok(), "expected imageScale={bad} to fail");
    }
}

#[test]
fn sequential_separate_scan_color_jpeg_preserves_chroma_when_recompressed() {
    // Odd 4:2:0 dimensions before and after downsampling expose partial MCU rows.
    let mut pixels = Vec::new();
    for y in 0..243 {
        for x in 0..195 {
            let t = ((x * 17 + y * 31) % 13) as u8;
            pixels.extend(if y < 147 {
                [214 + t, 30 + t, 30 + t]
            } else {
                [30 + t, 34 + t, 214 + t]
            });
        }
    }
    let render = |separate_scans: bool| {
        let mut jpeg = Vec::new();
        let mut encoder = Encoder::new(&mut jpeg, 96);
        encoder.set_sampling_factor(SamplingFactor::R_4_2_0);
        // Optimized Huffman tables make jpeg-encoder write one scan per component.
        encoder.set_optimized_huffman_tables(separate_scans);
        encoder.encode(&pixels, 195, 243, ColorType::Rgb).unwrap();
        let scans: Vec<_> = jpeg
            .windows(5)
            .filter(|w| w.starts_with(&[0xff, 0xda]))
            .map(|w| w[4])
            .collect();
        assert_eq!(
            scans,
            if separate_scans {
                &[1, 1, 1][..]
            } else {
                &[3][..]
            }
        );

        let scratch = Scratch::new("recompress-chroma");
        let mut pdf = Pdf::new();
        let image = pdf.document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 195, "Height" => 243,
                "BitsPerComponent" => 8, "ColorSpace" => "DeviceRGB", "Filter" => "DCTDecode",
            },
            jpeg,
        ));
        let page = add_page_with_box(
            &mut pdf,
            81,
            dictionary! { "XObject" => dictionary! { "Photo" => image } },
            "q 65 0 0 81 0 0 cm /Photo Do Q\n",
        );
        pdf.document
            .get_dictionary_mut(page)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 65.into(), 81.into()]);
        let source = scratch.path("source.pdf");
        let output = scratch.path("output.pdf");
        pdf.save(&source);
        let report = run_with(&scratch, "source.pdf", "output.pdf", 72.0, 82, 0.98, &[]);
        assert_eq!(report["pages"], json!([1]));
        let row = image_report(&report, image, "recompressed");
        assert_eq!(row["method"], "jpeg-recompress");
        assert!(row["recompressedBytes"].as_u64().unwrap() < row["sourceBytes"].as_u64().unwrap());
        let rows = pdfimages_list(&output);
        assert_eq!(rows.len(), 1);
        let photo = &rows[0];
        assert_eq!(photo.object_number, image.0);
        assert_eq!(
            (
                photo.width,
                photo.height,
                photo.color.as_str(),
                photo.components
            ),
            (65, 81, "rgb", 3)
        );

        // Verify the saved PDF with Poppler, independent of the decoder under test.
        let before = pdftoppm_page_pixels(&source, 1);
        let after = pdftoppm_page_pixels(&output, 1);
        assert_eq!(after.len(), 65 * 81 * 3);
        for x in [4, 32, 64] {
            for y in [2, 24, 45, 53, 67, 80] {
                let start = (y * 65 + x) * 3;
                let rgb = &after[start..start + 3];
                let expected = if y < 49 { [220, 36, 36] } else { [36, 40, 220] };
                for c in 0..3 {
                    assert!(
                        rgb[c].abs_diff(expected[c]) <= 25
                            && rgb[c].abs_diff(before[start + c]) <= 25,
                        "separate scans {separate_scans}, pixel ({x}, {y}) was {rgb:?}"
                    );
                }
            }
        }
        after
    };
    let interleaved = render(false);
    let planar = render(true);
    assert!(interleaved
        .iter()
        .zip(planar)
        .all(|(a, b)| a.abs_diff(b) <= 4));
}
