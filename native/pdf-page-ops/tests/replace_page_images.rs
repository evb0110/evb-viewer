#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::{content::Content, dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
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
            "evb-replace-page-images-{label}-{}-{nonce}",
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

struct Source {
    page: ObjectId,
    image: ObjectId,
    outline: ObjectId,
    link: ObjectId,
    stream_bytes: usize,
}

fn save_source(path: &Path, text_after_image: bool, form: bool, rotated: bool) -> Source {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pixels = vec![220; 200 * 120];
    let image_bytes = pixels.len();
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 200,
            "Height" => 120, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        pixels,
    ));
    let drawable = if form {
        document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                "Resources" => dictionary! {},
            },
            b"0 0 1 1 re f\n".to_vec(),
        ))
    } else {
        image
    };
    let text = "BT /F1 12 Tf 0 Tr 1 0 0 1 50 60 Tm (Searchable scan text) Tj ET\n";
    let draw = "q 200 0 0 120 0 0 cm /Scan Do Q\n";
    let content = if text_after_image {
        format!("{draw}{text}")
    } else {
        format!("{text}{draw}")
    };
    let stream_bytes = image_bytes + content.len();
    let contents = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font },
            "XObject" => dictionary! { "Scan" => drawable },
        },
        "Contents" => contents,
    });
    if rotated {
        let dictionary = document.get_dictionary_mut(page).unwrap();
        dictionary.set("Rotate", 90);
        dictionary.set(
            "CropBox",
            vec![30.into(), 40.into(), 190.into(), 100.into()],
        );
    }
    let link = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link",
        "Rect" => vec![50.into(), 50.into(), 100.into(), 70.into()],
        "A" => dictionary! {
            "S" => "GoTo", "D" => vec![Object::Reference(page), "Fit".into()],
        },
    });
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![Object::Reference(link)]);
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)],
        },
    );
    let outlines = document.new_object_id();
    let outline = document.add_object(dictionary! {
        "Title" => Object::string_literal("Scan"), "Parent" => outlines,
        "Dest" => vec![Object::Reference(page), "Fit".into()],
    });
    document.set_object(
        outlines,
        dictionary! {
            "Type" => "Outlines", "First" => outline, "Last" => outline, "Count" => 1,
        },
    );
    let catalog = document.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages, "Outlines" => outlines,
    });
    document.trailer.set("Root", catalog);
    document.save(path).unwrap();
    Source {
        page,
        image,
        outline,
        link,
        stream_bytes,
    }
}

fn save_replacement(path: &Path, large: bool, rotated_view: bool) {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let side = if large { 400 } else { 1 };
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => side,
            "Height" => side, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![220; (side * side) as usize],
    ));
    let (bbox, draw) = if rotated_view {
        ([11, 17, 71, 177], "q 60 0 0 160 11 17 cm /Im Do Q\n")
    } else {
        ([0, 0, 200, 120], "q 200 0 0 120 0 0 cm /Im Do Q\n")
    };
    let contents = document.add_object(Stream::new(dictionary! {}, draw.as_bytes().to_vec()));
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => bbox.into_iter().map(Object::from).collect::<Vec<_>>(),
        "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image } },
        "Contents" => contents,
    });
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)],
        },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    document.save(path).unwrap();
}

fn run(scratch: &Scratch, instructions: Value) -> Output {
    let instructions_path = scratch.path("instructions.json");
    fs::write(&instructions_path, instructions.to_string()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["replace-page-images", "--input"])
        .arg(scratch.path("source.pdf"))
        .arg("--output")
        .arg(scratch.path("output.pdf"))
        .arg("--instructions-file")
        .arg(instructions_path)
        .output()
        .unwrap()
}

fn instructions(scratch: &Scratch) -> Value {
    json!({
        "maxByteRatio": 0.9,
        "pages": [{ "pageNumber": 1, "replacement": scratch.path("replacement.pdf"),
                    "replacementPageNumber": 1 }],
    })
}

fn report(output: &Output, outcome: &str) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["format"], "evb-pdf-replace-page-images");
    assert_eq!(report["pages"].as_array().unwrap().len(), 1);
    assert_eq!(report["pages"][0]["pageNumber"], 1);
    assert_eq!(report["pages"][0]["outcome"], outcome);
    assert!(report["pages"][0]["sourceBytes"].as_u64().unwrap() > 0);
    report["pages"][0].clone()
}

fn referenced_objects(document: &Document, object: &Object, seen: &mut HashSet<ObjectId>) {
    match object {
        Object::Reference(id) if seen.insert(*id) => {
            referenced_objects(document, document.get_object(*id).unwrap(), seen);
        }
        Object::Array(items) => {
            for item in items {
                referenced_objects(document, item, seen);
            }
        }
        Object::Dictionary(dictionary) => {
            for (_, item) in dictionary.iter() {
                referenced_objects(document, item, seen);
            }
        }
        Object::Stream(stream) => {
            for (_, item) in stream.dict.iter() {
                referenced_objects(document, item, seen);
            }
        }
        _ => {}
    }
}

#[test]
fn searchable_image_replacement_preserves_navigation_and_invisible_extractable_text() {
    let scratch = Scratch::new("searchable-image");
    let source_path = scratch.path("source.pdf");
    let source = save_source(&source_path, false, false, false);
    let before = Document::load(&source_path).unwrap();
    assert_eq!(
        before.extract_text(&[1]).unwrap().trim(),
        "Searchable scan text"
    );
    save_replacement(&scratch.path("replacement.pdf"), false, false);

    let page_report = report(&run(&scratch, instructions(&scratch)), "replaced");
    assert_eq!(page_report["sourceBytes"], source.stream_bytes as u64);
    assert!(
        page_report["replacementBytes"].as_u64().unwrap() as f64
            <= source.stream_bytes as f64 * 0.9
    );
    let bytes = fs::read(scratch.path("output.pdf")).unwrap();
    assert!(bytes.starts_with(&fs::read(&source_path).unwrap()));
    let output = Document::load_mem(&bytes).unwrap();
    assert_eq!(
        output.get_pages().into_values().collect::<Vec<_>>(),
        vec![source.page]
    );
    let catalog = output.catalog().unwrap();
    let outlines = output
        .get_dictionary(catalog.get(b"Outlines").unwrap().as_reference().unwrap())
        .unwrap();
    assert_eq!(
        outlines.get(b"First").unwrap().as_reference().unwrap(),
        source.outline
    );
    let destination = output
        .get_dictionary(source.outline)
        .unwrap()
        .get(b"Dest")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(destination[0].as_reference().unwrap(), source.page);
    let page = output.get_dictionary(source.page).unwrap();
    assert_eq!(
        page.get(b"Annots").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        source.link
    );
    let action = output
        .get_dictionary(source.link)
        .unwrap()
        .get(b"A")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        action.get(b"D").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        source.page
    );
    assert_eq!(
        output.extract_text(&[1]).unwrap().trim(),
        "Searchable scan text"
    );

    let content = Content::decode(&output.get_page_content(source.page)).unwrap();
    let mut mode = 0;
    let mut modes = Vec::new();
    let mut text_shows = 0;
    for operation in content.operations {
        match operation.operator.as_str() {
            "q" => modes.push(mode),
            "Q" => mode = modes.pop().unwrap(),
            "Tr" => mode = operation.operands[0].as_i64().unwrap(),
            "Tj" | "TJ" | "'" | "\"" => {
                assert_eq!(mode, 3, "retained text must not paint over the replacement");
                text_shows += 1;
            }
            "Do" => assert_eq!(
                operation.operands[0].as_name().unwrap(),
                b"EvbOptimizedPage"
            ),
            _ => {}
        }
    }
    assert!(text_shows > 0);
    let mut referenced = HashSet::new();
    for key in [b"Contents".as_slice(), b"Resources".as_slice()] {
        referenced_objects(&output, page.get(key).unwrap(), &mut referenced);
    }
    assert!(
        !referenced.contains(&source.image),
        "old image is still reachable from the page"
    );
}

#[test]
fn larger_replacement_reports_not_smaller_without_writing_output() {
    let scratch = Scratch::new("larger");
    let source = save_source(&scratch.path("source.pdf"), false, false, false);
    save_replacement(&scratch.path("replacement.pdf"), true, false);
    let page_report = report(&run(&scratch, instructions(&scratch)), "not-smaller");
    assert_eq!(page_report["sourceBytes"], source.stream_bytes as u64);
    assert!(page_report["replacementBytes"].as_u64().unwrap() > source.stream_bytes as u64);
    assert!(!scratch.path("output.pdf").exists());
}

#[test]
fn text_drawn_after_image_reports_visible_text_without_writing_output() {
    let scratch = Scratch::new("visible-text");
    save_source(&scratch.path("source.pdf"), true, false, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    let page_report = report(&run(&scratch, instructions(&scratch)), "visible-text");
    assert_eq!(page_report["replacementBytes"], 0);
    assert!(!scratch.path("output.pdf").exists());
}

#[test]
fn drawn_form_reports_form_xobject_without_writing_output() {
    let scratch = Scratch::new("form");
    save_source(&scratch.path("source.pdf"), false, true, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    let page_report = report(&run(&scratch, instructions(&scratch)), "form-xobject");
    assert_eq!(page_report["replacementBytes"], 0);
    assert!(!scratch.path("output.pdf").exists());
}

#[test]
fn rotated_offset_crop_maps_replacement_bbox_exactly_to_page_view() {
    let scratch = Scratch::new("rotated-crop");
    let source = save_source(&scratch.path("source.pdf"), false, false, true);
    save_replacement(&scratch.path("replacement.pdf"), false, true);
    report(&run(&scratch, instructions(&scratch)), "replaced");
    let output = Document::load(scratch.path("output.pdf")).unwrap();
    let page = output.get_dictionary(source.page).unwrap();
    assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 90);
    let numbers = |objects: &[Object]| {
        objects
            .iter()
            .map(|object| f64::from(object.as_float().unwrap()))
            .collect::<Vec<_>>()
    };
    let view = numbers(page.get(b"CropBox").unwrap().as_array().unwrap());
    assert_eq!(view, vec![30.0, 40.0, 190.0, 100.0]);
    let xobjects = page
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap();
    let form = output
        .get_object(
            xobjects
                .get(b"EvbOptimizedPage")
                .unwrap()
                .as_reference()
                .unwrap(),
        )
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        form.dict.get(b"Subtype").unwrap().as_name().unwrap(),
        b"Form"
    );
    let bbox = numbers(form.dict.get(b"BBox").unwrap().as_array().unwrap());
    assert_eq!(bbox, vec![11.0, 17.0, 71.0, 177.0]);
    let content = Content::decode(&output.get_page_content(source.page)).unwrap();
    let draw = content
        .operations
        .iter()
        .position(|operation| operation.operator == "Do")
        .unwrap();
    let placement = &content.operations[draw - 1];
    assert_eq!(placement.operator, "cm");
    let matrix = numbers(&placement.operands);
    let corners = |rect: &[f64]| {
        [
            (rect[0], rect[1]),
            (rect[2], rect[1]),
            (rect[2], rect[3]),
            (rect[0], rect[3]),
        ]
    };
    let expected = corners(&view);
    let mut matched = HashSet::new();
    for (x, y) in corners(&bbox) {
        let point = (
            matrix[0] * x + matrix[2] * y + matrix[4],
            matrix[1] * x + matrix[3] * y + matrix[5],
        );
        let index = expected
            .iter()
            .position(|&(x, y)| (point.0 - x).abs() < 0.001 && (point.1 - y).abs() < 0.001)
            .unwrap_or_else(|| {
                panic!("transformed BBox corner {point:?} is outside page view {view:?}")
            });
        assert!(
            matched.insert(index),
            "two corners mapped onto the same page-view corner"
        );
    }
    assert_eq!(matched.len(), 4);
}

#[test]
fn invalid_instructions_report_invalid_request_without_writing_output() {
    let scratch = Scratch::new("invalid-instructions");
    save_source(&scratch.path("source.pdf"), false, false, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    let valid = instructions(&scratch);
    let mut cases = Vec::new();
    let mut duplicate = valid.clone();
    duplicate["pages"]
        .as_array_mut()
        .unwrap()
        .push(valid["pages"][0].clone());
    cases.push(duplicate);
    for field in ["pageNumber", "replacementPageNumber"] {
        let mut zero = valid.clone();
        zero["pages"][0][field] = json!(0);
        cases.push(zero);
    }
    for ratio in [-0.1, 0.0, 1.01] {
        let mut invalid_ratio = valid.clone();
        invalid_ratio["maxByteRatio"] = json!(ratio);
        cases.push(invalid_ratio);
    }
    for case in cases {
        let output = run(&scratch, case.clone());
        assert!(
            !output.status.success(),
            "accepted invalid instructions: {case}"
        );
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "invalid-request", "{case}: {error}");
        assert!(!scratch.path("output.pdf").exists());
    }
}

fn rewrite_page_content(path: &Path, page: ObjectId, content: &str) {
    let mut document = Document::load(path).unwrap();
    let contents = document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Contents", contents);
    document.save(path).unwrap();
}

#[test]
fn drawing_over_the_scan_keeps_the_page_and_drawing_under_it_does_not() {
    let scratch = Scratch::new("drawing");
    let source_path = scratch.path("source.pdf");
    let source = save_source(&source_path, false, false, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    rewrite_page_content(
        &source_path,
        source.page,
        "q 200 0 0 120 0 0 cm /Scan Do Q\n0 0 1 RG 10 60 m 190 60 l S\n",
    );
    let page_report = report(&run(&scratch, instructions(&scratch)), "visible-drawing");
    assert_eq!(page_report["replacementBytes"], 0);
    assert!(!scratch.path("output.pdf").exists());

    // A background fill the opaque scan covers is not part of what the page shows.
    rewrite_page_content(
        &source_path,
        source.page,
        "1 1 1 rg 0 0 200 120 re f\nq 200 0 0 120 0 0 cm /Scan Do Q\n",
    );
    report(&run(&scratch, instructions(&scratch)), "replaced");
    assert!(scratch.path("output.pdf").exists());
}

#[test]
fn a_clipped_or_translucent_scan_does_not_hide_what_was_drawn_before_it() {
    let scratch = Scratch::new("clipped-cover");
    let source_path = scratch.path("source.pdf");
    let source = save_source(&source_path, false, false, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    // The clip leaves the right half of the line visible beside the scan.
    rewrite_page_content(
        &source_path,
        source.page,
        "0 0 1 RG 10 60 m 190 60 l S\nq 0 0 100 120 re W n 200 0 0 120 0 0 cm /Scan Do Q\n",
    );
    report(&run(&scratch, instructions(&scratch)), "visible-drawing");
    assert!(!scratch.path("output.pdf").exists());

    // Text under a scan drawn through an extended graphics state may show through.
    let mut document = Document::load(&source_path).unwrap();
    let state =
        document.add_object(dictionary! { "Type" => "ExtGState", "CA" => 0.5, "ca" => 0.5 });
    let resources = document
        .get_dictionary_mut(source.page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap();
    resources.set("ExtGState", dictionary! { "Half" => state });
    document.save(&source_path).unwrap();
    rewrite_page_content(
        &source_path,
        source.page,
        "BT /F1 12 Tf 1 0 0 1 50 60 Tm (Searchable scan text) Tj ET\nq /Half gs 200 0 0 120 0 0 cm /Scan Do Q\n",
    );
    report(&run(&scratch, instructions(&scratch)), "visible-text");
    assert!(!scratch.path("output.pdf").exists());
}

#[test]
fn images_the_page_does_not_draw_are_not_counted_as_its_bytes() {
    let scratch = Scratch::new("shared-xobjects");
    let source_path = scratch.path("source.pdf");
    let source = save_source(&source_path, false, false, false);
    // Scanners may give every page one /XObject dictionary naming all images.
    let mut document = Document::load(&source_path).unwrap();
    let other_page_image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1000,
            "Height" => 1000, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![128; 1000 * 1000],
    ));
    document
        .get_dictionary_mut(source.page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .get_mut(b"XObject")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("OtherPage", other_page_image);
    document.save(&source_path).unwrap();
    save_replacement(&scratch.path("replacement.pdf"), true, false);

    let page_report = report(&run(&scratch, instructions(&scratch)), "not-smaller");
    assert_eq!(page_report["sourceBytes"], source.stream_bytes as u64);
    assert!(!scratch.path("output.pdf").exists());
}

fn semantic_replacement_case(kind: &str, expected: &str) {
    let scratch = Scratch::new(kind);
    let source = save_source(&scratch.path("source.pdf"), false, false, false);
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    let mut document = Document::load(scratch.path("source.pdf")).unwrap();
    let layer = document.add_object(
        dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Hidden image") },
    );
    let content = document.get_page_content(source.page);
    let mut prefix = "";
    match kind {
        "page-key" => document
            .get_dictionary_mut(source.page)
            .unwrap()
            .set("StructParents", 0),
        "image-key" => document
            .get_object_mut(source.image)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set("StructParent", 0),
        "image-ocg" => document
            .get_object_mut(source.image)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set("OC", layer),
        "image-ocmd" => {
            let membership = document.add_object(dictionary! { "Type" => "OCMD", "OCGs" => vec![Object::Reference(layer)], "P" => "AllOn" });
            document
                .get_object_mut(source.image)
                .unwrap()
                .as_stream_mut()
                .unwrap()
                .dict
                .set("OC", membership);
        }
        "direct-properties" => prefix = "/Figure <</MCID 0 /ActualText (Preserved text)>> BDC\n",
        "named-properties" => prefix = "/Figure /Semantics BDC\n",
        "ocg-bdc" => prefix = "/OC /Hidden BDC\n",
        "artifact-control" => prefix = "/Artifact BMC\n",
        "stream-key" => {}
        "stream-oc" => {}
        _ => panic!("unknown case {kind}"),
    }
    let mut stream = Stream::new(
        dictionary! {},
        [
            prefix.as_bytes(),
            content.as_slice(),
            if prefix.is_empty() { b"" } else { b"EMC\n" },
        ]
        .concat(),
    );
    if kind == "stream-key" {
        stream.dict.set("StructParents", 0);
    }
    if kind == "stream-oc" {
        stream.dict.set("OC", layer);
    }
    let contents = document.add_object(stream);
    document
        .get_dictionary_mut(source.page)
        .unwrap()
        .set("Contents", contents);
    let resources = document
        .get_dictionary_mut(source.page)
        .unwrap()
        .get_mut(b"Resources")
        .unwrap()
        .as_dict_mut()
        .unwrap();
    resources.set("Properties", dictionary! { "Hidden" => layer, "Semantics" => dictionary! { "MCID" => 0, "Alt" => Object::string_literal("Figure") } });
    document.save(scratch.path("source.pdf")).unwrap();
    let before = fs::read(scratch.path("source.pdf")).unwrap();
    let output = run(&scratch, instructions(&scratch));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["pages"][0]["outcome"], expected, "{kind}: {value}");
    assert_eq!(fs::read(scratch.path("source.pdf")).unwrap(), before);
    assert_eq!(scratch.path("output.pdf").exists(), expected == "replaced");
}

#[test]
fn replacement_preserves_tagged_page_image_stream_and_property_bindings() {
    for kind in [
        "page-key",
        "image-key",
        "stream-key",
        "direct-properties",
        "named-properties",
    ] {
        semantic_replacement_case(kind, "tagged-content");
    }
}

#[test]
fn replacement_preserves_ocg_ocmd_and_optional_marked_content() {
    for kind in ["image-ocg", "image-ocmd", "stream-oc", "ocg-bdc"] {
        semantic_replacement_case(kind, "optional-content");
    }
}

#[test]
fn replacement_still_accepts_untagged_artifact_marked_content() {
    semantic_replacement_case("artifact-control", "replaced");
}

#[test]
fn replacement_keeps_the_original_page_when_source_actual_text_is_not_supported() {
    for named in [false, true] {
        let scratch = Scratch::new("source-actual-text");
        let source_path = scratch.path("source.pdf");
        let source = save_source(&source_path, false, false, false);
        let mut document = Document::load(&source_path).unwrap();
        let props = if named {
            "/Correction"
        } else {
            "<< /ActualText (Recognized) >>"
        };
        let content = document.add_object(Stream::new(dictionary! {}, format!("/Span {props} BDC BT /F1 12 Tf 3 Tr 1 0 0 1 50 60 Tm (X) Tj ET EMC q 200 0 0 120 0 0 cm /Scan Do Q").into_bytes()));
        document
            .get_dictionary_mut(source.page)
            .unwrap()
            .set("Contents", content);
        if named {
            let resources = document
                .get_dictionary_mut(source.page)
                .unwrap()
                .get_mut(b"Resources")
                .unwrap()
                .as_dict_mut()
                .unwrap();
            resources.set("Properties", dictionary! {"Correction" => dictionary! {"ActualText" => Object::string_literal("Recognized")}});
        }
        document.save(&source_path).unwrap();
        let before = fs::read(&source_path).unwrap();
        let extract = |path: &Path| {
            Command::new(external_tool::tool_path(
                "PDFTOTEXT_PATH",
                "poppler",
                "pdftotext",
            ))
            .args(["-layout"])
            .arg(path)
            .arg("-")
            .output()
            .unwrap()
        };
        let original = extract(&source_path);
        assert!(original.status.success());
        assert!(String::from_utf8_lossy(&original.stdout).contains("Recognized"));
        save_replacement(&scratch.path("replacement.pdf"), false, false);
        let result = run(&scratch, instructions(&scratch));
        report(&result, "tagged-content");
        assert_eq!(fs::read(&source_path).unwrap(), before);
        let output = scratch.path("output.pdf");
        if output.exists() {
            assert_eq!(fs::read(&output).unwrap(), before);
            assert_eq!(extract(&output).stdout, original.stdout);
            Document::load(&output).unwrap();
        }
    }
}

#[test]
fn replacement_preserves_inherited_resources_on_replacement_pages() {
    for (label, page_resources_null, indirect_parent_resources) in [
        ("null-direct-parent", true, false),
        ("omitted-indirect-parent", false, true),
    ] {
        let scratch = Scratch::new(&format!("inherited-replacement-{label}"));
        let source_path = scratch.path("source.pdf");
        save_source(&source_path, false, false, false);

        // Build replacement PDF whose dark-gray image resource is inherited from /Pages.
        let replacement_path = scratch.path("replacement.pdf");
        let mut replacement = Document::with_version("1.7");
        let pages = replacement.new_object_id();
        let dark = replacement.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 1,
                "Height" => 1, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            vec![16u8],
        ));
        let contents = replacement.add_object(Stream::new(
            dictionary! {},
            b"q 200 0 0 120 0 0 cm /Scan Do Q\n".to_vec(),
        ));
        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Contents" => contents,
        };
        if page_resources_null {
            page_dict.set("Resources", Object::Null);
        }
        let page = replacement.add_object(page_dict);
        let parent_resources = if indirect_parent_resources {
            let res_id = replacement.add_object(dictionary! {
                "XObject" => dictionary! { "Scan" => dark },
            });
            Object::Reference(res_id)
        } else {
            Object::Dictionary(dictionary! {
                "XObject" => dictionary! { "Scan" => dark },
            })
        };
        replacement.set_object(
            pages,
            dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => vec![Object::Reference(page)],
                "Resources" => parent_resources,
            },
        );
        let catalog = replacement.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
        });
        replacement.trailer.set("Root", catalog);
        replacement.save(&replacement_path).unwrap();

        let original_text = Command::new(external_tool::tool_path(
            "PDFTOTEXT_PATH",
            "poppler",
            "pdftotext",
        ))
        .arg(&source_path)
        .arg("-")
        .output()
        .unwrap();
        assert!(original_text.status.success());

        report(&run(&scratch, instructions(&scratch)), "replaced");
        let output_path = scratch.path("output.pdf");

        let rendered = Command::new(external_tool::tool_path(
            "PDFTOPPM_PATH",
            "poppler",
            "pdftoppm",
        ))
        .args(["-r", "72", "-singlefile", "-f", "1", "-l", "1"])
        .arg(&output_path)
        .output()
        .unwrap();
        assert!(
            rendered.status.success(),
            "pdftoppm failed for {label}: {}",
            String::from_utf8_lossy(&rendered.stderr)
        );
        let stderr = String::from_utf8_lossy(&rendered.stderr);
        assert!(
            !stderr.contains("unknown") && !stderr.contains("Syntax Error"),
            "unexpected pdftoppm stderr for {label}: {stderr}"
        );
        let mut parts = rendered.stdout.splitn(4, |byte| *byte == b'\n');
        assert_eq!(parts.next().unwrap(), b"P6");
        let _dims = parts.next().unwrap();
        assert_eq!(parts.next().unwrap(), b"255");
        let pixels = parts.next().unwrap();
        assert!(!pixels.is_empty());
        // The replacement image is dark gray (16), not blank white (255).
        assert!(
            pixels.iter().all(|&channel| channel < 40),
            "expected dark replacement pixels for {label}, got sample {:?}",
            &pixels[..pixels.len().min(12)]
        );

        let replaced_text = Command::new(external_tool::tool_path(
            "PDFTOTEXT_PATH",
            "poppler",
            "pdftotext",
        ))
        .arg(&output_path)
        .arg("-")
        .output()
        .unwrap();
        assert!(replaced_text.status.success());
        assert_eq!(
            replaced_text.stdout, original_text.stdout,
            "pdftotext output changed for {label}"
        );
    }
}

#[test]
fn extgstate_font_hidden_text_is_preserved_as_explicit_tf_without_copying_gs() {
    for (label, inherited_resources) in [("direct-resources", false), ("inherited-resources", true)]
    {
        let scratch = Scratch::new(&format!("extgstate-font-{label}"));
        let source_path = scratch.path("source.pdf");
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 220,
                "Height" => 220,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![200u8; 220 * 220],
        ));
        // Include opacity and blend entries alongside `/Font` to prove `gs` is
        // not copied into the retained hidden-text stream.
        let ext_g_state = document.add_object(dictionary! {
            "Type" => "ExtGState",
            "CA" => 0.5,
            "ca" => 0.5,
            "BM" => "Multiply",
            "Font" => vec![Object::Reference(font), 15.into()],
        });
        let content_bytes =
            b"q 200 0 0 200 0 0 cm /Scan Do Q\nq /S gs BT 3 Tr 20 100 Td (STATE-FONT) Tj ET Q\n"
                .to_vec();
        let contents = document.add_object(Stream::new(dictionary! {}, content_bytes));
        let resources = dictionary! {
            "XObject" => dictionary! { "Scan" => image },
            "ExtGState" => dictionary! { "S" => ext_g_state },
        };
        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => contents,
        };
        if inherited_resources {
            page_dict.set("Resources", Object::Null);
        } else {
            page_dict.set("Resources", resources.clone());
        }
        let page = document.add_object(page_dict);
        let mut pages_dict = dictionary! {
            "Type" => "Pages",
            "Count" => 1,
            "Kids" => vec![Object::Reference(page)],
        };
        if inherited_resources {
            pages_dict.set("Resources", resources);
        }
        document.set_object(pages, pages_dict);
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        document.save(&source_path).unwrap();
        save_replacement(&scratch.path("replacement.pdf"), false, false);

        report(&run(&scratch, instructions(&scratch)), "replaced");
        let output_path = scratch.path("output.pdf");

        let pdftotext = Command::new(external_tool::tool_path(
            "PDFTOTEXT_PATH",
            "poppler",
            "pdftotext",
        ))
        .arg(&output_path)
        .arg("-")
        .output()
        .unwrap();
        assert!(
            pdftotext.status.success(),
            "pdftotext failed for {label}: {}",
            String::from_utf8_lossy(&pdftotext.stderr)
        );
        let stderr = String::from_utf8_lossy(&pdftotext.stderr);
        assert!(
            !stderr.contains("Syntax Error") && !stderr.contains("No font in show"),
            "unexpected pdftotext stderr for {label}: {stderr}"
        );
        assert!(
            String::from_utf8_lossy(&pdftotext.stdout).contains("STATE-FONT"),
            "expected STATE-FONT for {label}, got: {}",
            String::from_utf8_lossy(&pdftotext.stdout)
        );

        let output = Document::load(&output_path).unwrap();
        let output_page = output.get_dictionary(page).unwrap();
        let output_resources = output_page.get(b"Resources").unwrap().as_dict().unwrap();
        assert!(
            output_resources.get(b"ExtGState").is_err(),
            "{label}: output page must not copy /ExtGState"
        );
        let output_fonts = output_resources.get(b"Font").unwrap().as_dict().unwrap();
        assert_eq!(output_fonts.len(), 1, "{label}: expected one scoped /Font");
        let (scoped_name, scoped_ref) = output_fonts.iter().next().unwrap();
        assert_eq!(scoped_ref.as_reference().unwrap(), font);

        let decoded = Content::decode(&output.get_page_content(page)).unwrap();
        assert!(
            decoded.operations.iter().all(|op| op.operator != "gs"),
            "{label}: output stream must not copy gs operators"
        );
        let tf_op = decoded
            .operations
            .iter()
            .find(|op| op.operator == "Tf")
            .expect("expected explicit Tf operator in output");
        assert_eq!(tf_op.operands[0].as_name().unwrap(), scoped_name.as_slice());
        assert_eq!(tf_op.operands[1].as_i64().unwrap(), 15);
    }
}

#[test]
fn unpreservable_extgstate_or_missing_font_declines_page_without_broken_text() {
    for kind in [
        "dangling-font",
        "malformed-font-array",
        "non-dict-font",
        "no-font-at-all",
    ] {
        let scratch = Scratch::new(&format!("bad-gs-font-{kind}"));
        let source_path = scratch.path("source.pdf");
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 220,
                "Height" => 220,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![200u8; 220 * 220],
        ));
        let mut resources = dictionary! {
            "XObject" => dictionary! { "Scan" => image },
        };
        let content_bytes = match kind {
            "dangling-font" => {
                let gs = document.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "Font" => vec![Object::Reference((999, 0)), 15.into()],
                });
                resources.set("ExtGState", dictionary! { "S" => gs });
                b"q 200 0 0 200 0 0 cm /Scan Do Q\n/S gs BT 3 Tr 20 100 Td (BROKEN) Tj ET\n"
                    .to_vec()
            }
            "malformed-font-array" => {
                let gs = document.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "Font" => vec![Object::Reference(font)],
                });
                resources.set("ExtGState", dictionary! { "S" => gs });
                b"q 200 0 0 200 0 0 cm /Scan Do Q\n/S gs BT 3 Tr 20 100 Td (BROKEN) Tj ET\n"
                    .to_vec()
            }
            "non-dict-font" => {
                let gs = document.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "Font" => vec![42.into(), 15.into()],
                });
                resources.set("ExtGState", dictionary! { "S" => gs });
                b"q 200 0 0 200 0 0 cm /Scan Do Q\n/S gs BT 3 Tr 20 100 Td (BROKEN) Tj ET\n"
                    .to_vec()
            }
            "no-font-at-all" => {
                b"q 200 0 0 200 0 0 cm /Scan Do Q\nBT 3 Tr 20 100 Td (ORPHAN) Tj ET\n".to_vec()
            }
            _ => unreachable!(),
        };
        let contents = document.add_object(Stream::new(dictionary! {}, content_bytes));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => resources,
            "Contents" => contents,
        });
        document.set_object(
            pages,
            dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => vec![Object::Reference(page)],
            },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        document.save(&source_path).unwrap();
        save_replacement(&scratch.path("replacement.pdf"), false, false);

        report(&run(&scratch, instructions(&scratch)), "unsupported-text");
        assert!(
            !scratch.path("output.pdf").exists(),
            "{kind}: must not write output when replacement is declined"
        );
    }
}

#[test]
fn nested_contents_arrays_are_traversed_in_order_for_replacement_and_classification() {
    // Part 1: nested `/Contents` holding both hidden text and a full-page scan
    // replaces cleanly and preserves the hidden text from the nested stream.
    let scratch = Scratch::new("nested-contents-replace");
    let source_path = scratch.path("source.pdf");
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 220,
            "Height" => 220,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![200u8; 220 * 220],
    ));
    let hidden_stream = document.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 3 Tr 20 100 Td (NESTED-HIDDEN) Tj ET\n".to_vec(),
    ));
    let scan_stream = document.add_object(Stream::new(
        dictionary! {},
        b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
    ));
    let inner_text = document.add_object(Object::Array(vec![Object::Reference(hidden_stream)]));
    let inner_scan = document.add_object(Object::Array(vec![Object::Reference(scan_stream)]));
    let outer = document.add_object(Object::Array(vec![
        Object::Reference(inner_text),
        Object::Reference(inner_scan),
    ]));
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font },
            "XObject" => dictionary! { "Scan" => image },
        },
        "Contents" => outer,
    });
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages",
            "Count" => 1,
            "Kids" => vec![Object::Reference(page)],
        },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    document.save(&source_path).unwrap();
    save_replacement(&scratch.path("replacement.pdf"), false, false);

    let page_report = report(&run(&scratch, instructions(&scratch)), "replaced");
    assert!(page_report["sourceBytes"].as_u64().unwrap() >= (220 * 220) as u64);
    let output_path = scratch.path("output.pdf");
    let pdftotext = Command::new(external_tool::tool_path(
        "PDFTOTEXT_PATH",
        "poppler",
        "pdftotext",
    ))
    .arg(&output_path)
    .arg("-")
    .output()
    .unwrap();
    assert!(pdftotext.status.success());
    assert!(
        String::from_utf8_lossy(&pdftotext.stdout).contains("NESTED-HIDDEN"),
        "expected NESTED-HIDDEN in pdftotext output, got: {}",
        String::from_utf8_lossy(&pdftotext.stdout)
    );
    let rendered = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args(["-r", "72", "-singlefile", "-f", "1", "-l", "1"])
    .arg(&output_path)
    .output()
    .unwrap();
    assert!(rendered.status.success());
    let stderr = String::from_utf8_lossy(&rendered.stderr);
    assert!(
        !stderr.contains("Syntax Error") && !stderr.contains("Weird"),
        "unexpected pdftoppm stderr: {stderr}"
    );

    // Part 2: visible text inside a nested `/Contents` stream must be detected,
    // never silently omitted.
    let visible_stream = document.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 0 Tr 20 100 Td (NESTED-VISIBLE) Tj ET\n".to_vec(),
    ));
    let inner_visible = document.add_object(Object::Array(vec![Object::Reference(visible_stream)]));
    let outer_visible = document.add_object(Object::Array(vec![
        Object::Reference(inner_scan),
        Object::Reference(inner_visible),
    ]));
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Contents", outer_visible);
    document.save(&source_path).unwrap();
    let _ = fs::remove_file(&output_path);
    report(&run(&scratch, instructions(&scratch)), "visible-text");
    assert!(!output_path.exists());
}

#[test]
fn multi_page_unreadable_contents_tree_skips_only_that_page_and_replaces_others() {
    for (kind, expected_page2_outcome) in [
        ("cyclic-array", "unsupported-text"),
        ("excessive-nesting", "unsupported-text"),
        ("non-stream-element", "unsupported-text"),
        ("indirect-dict", "unsupported-text"),
        ("dangling-stream-ref", "no-images"),
        ("unknown-filter", "unsupported-text"),
        ("corrupt-brotli", "unsupported-text"),
        ("malformed-filter", "unsupported-text"),
    ] {
        let scratch = Scratch::new(&format!("multipage-bad-contents-{kind}"));
        let source_path = scratch.path("source.pdf");
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 220,
                "Height" => 220,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![200u8; 220 * 220],
        ));
        let make_ok_page = |document: &mut Document, label: &str| {
            let content = format!(
                "BT /F1 12 Tf 3 Tr 20 100 Td ({label}) Tj ET\nq 200 0 0 200 0 0 cm /Scan Do Q\n"
            );
            let stream = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font },
                    "XObject" => dictionary! { "Scan" => image },
                },
                "Contents" => stream,
            })
        };
        let page1 = make_ok_page(&mut document, "PAGE-ONE-OK");
        let bad_contents = match kind {
            "cyclic-array" => {
                let a = document.new_object_id();
                let b = document.new_object_id();
                document.set_object(a, Object::Array(vec![Object::Reference(b)]));
                document.set_object(b, Object::Array(vec![Object::Reference(a)]));
                Object::Reference(a)
            }
            "excessive-nesting" => {
                let leaf = document.add_object(Stream::new(
                    dictionary! {},
                    b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
                ));
                let mut current = Object::Reference(leaf);
                for _ in 0..6 {
                    let next = document.add_object(Object::Array(vec![current]));
                    current = Object::Reference(next);
                }
                current
            }
            "non-stream-element" => Object::Array(vec![42.into()]),
            "indirect-dict" => {
                let dict = document.add_object(dictionary! { "NotAStream" => true });
                Object::Array(vec![Object::Reference(dict)])
            }
            "dangling-stream-ref" => Object::Array(vec![Object::Reference((9999, 0))]),
            "unknown-filter" => {
                let scan_stream = document.add_object(Stream::new(
                    dictionary! {},
                    b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
                ));
                let bad_stream = document.add_object(Stream::new(
                    dictionary! { "Filter" => "UnknownFilter" },
                    b"ignored".to_vec(),
                ));
                Object::Array(vec![
                    Object::Reference(scan_stream),
                    Object::Reference(bad_stream),
                ])
            }
            "corrupt-brotli" => {
                let scan_stream = document.add_object(Stream::new(
                    dictionary! {},
                    b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
                ));
                let bad_stream = document.add_object(Stream::new(
                    dictionary! { "Filter" => "BrotliDecode" },
                    b"not-valid-brotli-stream".to_vec(),
                ));
                Object::Array(vec![
                    Object::Reference(scan_stream),
                    Object::Reference(bad_stream),
                ])
            }
            "malformed-filter" => {
                let scan_stream = document.add_object(Stream::new(
                    dictionary! {},
                    b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
                ));
                let bad_stream = document.add_object(Stream::new(
                    dictionary! { "Filter" => 123 },
                    b"q 200 0 0 200 0 0 cm /Scan Do Q\n".to_vec(),
                ));
                Object::Array(vec![
                    Object::Reference(scan_stream),
                    Object::Reference(bad_stream),
                ])
            }
            _ => unreachable!(),
        };
        let page2 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font },
                "XObject" => dictionary! { "Scan" => image },
            },
            "Contents" => bad_contents.clone(),
        });
        let page3 = make_ok_page(&mut document, "PAGE-THREE-OK");
        document.set_object(
            pages,
            dictionary! {
                "Type" => "Pages",
                "Count" => 3,
                "Kids" => vec![
                    Object::Reference(page1),
                    Object::Reference(page2),
                    Object::Reference(page3),
                ],
            },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        document.save(&source_path).unwrap();
        save_replacement(&scratch.path("replacement.pdf"), false, false);

        let replacement_path = scratch.path("replacement.pdf");
        let output = run(
            &scratch,
            json!({
                "maxByteRatio": 0.9,
                "pages": [
                    { "pageNumber": 1, "replacement": replacement_path, "replacementPageNumber": 1 },
                    { "pageNumber": 2, "replacement": replacement_path, "replacementPageNumber": 1 },
                    { "pageNumber": 3, "replacement": replacement_path, "replacementPageNumber": 1 },
                ],
            }),
        );
        assert!(
            output.status.success(),
            "{kind}: command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let outcomes: Vec<&str> = value["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(
            outcomes,
            vec!["replaced", expected_page2_outcome, "replaced"],
            "{kind}: unexpected outcomes: {value}"
        );

        let output_path = scratch.path("output.pdf");
        assert!(output_path.exists(), "{kind}: output PDF must be written");
        let saved = Document::load(&output_path).unwrap();
        assert_eq!(saved.get_pages().len(), 3);
        assert_eq!(
            saved
                .get_dictionary(page2)
                .unwrap()
                .get(b"Contents")
                .unwrap(),
            &bad_contents,
            "{kind}: skipped page 2 /Contents must remain untouched"
        );
        for (page_id, expected_text) in [(page1, "PAGE-ONE-OK"), (page3, "PAGE-THREE-OK")] {
            let xobjects = saved
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Resources")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"XObject")
                .unwrap()
                .as_dict()
                .unwrap();
            assert!(
                xobjects.has(b"EvbOptimizedPage"),
                "{kind}: page {page_id:?} was not replaced"
            );
            let extracted = saved
                .extract_text(&[if page_id == page1 { 1 } else { 3 }])
                .unwrap();
            assert!(
                extracted.contains(expected_text),
                "{kind}: missing hidden text {expected_text}, got {extracted:?}"
            );
        }
    }
}

fn run_classify(scratch: &Scratch, pages_spec: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"));
    command
        .args(["classify-page-images", "--input"])
        .arg(scratch.path("source.pdf"));
    if let Some(spec) = pages_spec {
        let pages_path = scratch.path("pages.txt");
        fs::write(&pages_path, spec).unwrap();
        command.arg("--pages-file").arg(pages_path);
    }
    command.output().unwrap()
}

#[test]
fn classify_page_images_matches_writer_source_outcomes_for_all_categories() {
    let scratch = Scratch::new("classify-matrix");
    let source_path = scratch.path("source.pdf");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 200,
            "Height" => 120, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![220; 200 * 120],
    ));
    let form = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Resources" => dictionary! {},
        },
        b"0 0 1 1 re f\n".to_vec(),
    ));
    let layer = document
        .add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Hidden") });

    // 1: eligible searchable scan
    // 2: visible-text
    // 3: visible-drawing
    // 4: form-xobject
    // 5: no-images
    // 6: tagged-content
    // 7: optional-content
    // 8: unsupported-text (hidden text referencing missing font /FMissing)
    let page_specs: &[(&str, bool)] = &[
        ("BT /F1 12 Tf 3 Tr 10 20 Td (OCR) Tj ET\nq 200 0 0 120 0 0 cm /Scan Do Q\n", false),
        ("BT /F1 12 Tf 10 20 Td (Visible) Tj ET\n", false),
        ("q 200 0 0 120 0 0 cm /Scan Do Q\n0 0 1 RG 10 60 m 190 60 l S\n", false),
        ("q 200 0 0 120 0 0 cm /Form Do Q\n", false),
        ("q Q\n", false),
        ("/Figure <</MCID 0>> BDC\nq 200 0 0 120 0 0 cm /Scan Do Q\nEMC\n", false),
        ("/OC /Hidden BDC\nq 200 0 0 120 0 0 cm /Scan Do Q\nEMC\n", false),
        ("BT /FMissing 12 Tf 3 Tr 10 20 Td (MissingFont) Tj ET\nq 200 0 0 120 0 0 cm /Scan Do Q\n", false),
    ];
    let mut kids = Vec::new();
    for &(content_text, _) in page_specs {
        let contents = document.add_object(Stream::new(
            dictionary! {},
            content_text.as_bytes().to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font },
                "XObject" => dictionary! { "Scan" => image, "Form" => form },
                "Properties" => dictionary! { "Hidden" => layer },
            },
            "Contents" => contents,
        });
        kids.push(Object::Reference(page));
    }
    document.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog);
    document.save(&source_path).unwrap();

    let expected = [
        "eligible",
        "visible-text",
        "visible-drawing",
        "form-xobject",
        "no-images",
        "tagged-content",
        "optional-content",
        "unsupported-text",
    ];

    // Full document (no --pages-file)
    let all_output = run_classify(&scratch, None);
    assert!(
        all_output.status.success(),
        "{}",
        String::from_utf8_lossy(&all_output.stderr)
    );
    let all_report: Value = serde_json::from_slice(&all_output.stdout).unwrap();
    assert_eq!(all_report["format"], "evb-pdf-classify-page-images");
    assert_eq!(all_report["pageCount"], 8);
    let all_outcomes: Vec<&str> = all_report["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(all_outcomes, expected);

    // Selected subset via --pages-file
    let subset_output = run_classify(&scratch, Some("1\n4-6\n8\n"));
    assert!(
        subset_output.status.success(),
        "{}",
        String::from_utf8_lossy(&subset_output.stderr)
    );
    let subset_report: Value = serde_json::from_slice(&subset_output.stdout).unwrap();
    assert_eq!(subset_report["pageCount"], 8);
    let subset_pairs: Vec<(u64, &str)> = subset_report["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["pageNumber"].as_u64().unwrap(),
                entry["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        subset_pairs,
        vec![
            (1, "eligible"),
            (4, "form-xobject"),
            (5, "no-images"),
            (6, "tagged-content"),
            (8, "unsupported-text"),
        ]
    );

    // Verify exact parity with replace-page-images on all 8 pages
    save_replacement(&scratch.path("replacement.pdf"), false, false);
    let replacement_path = scratch.path("replacement.pdf");
    let replace_output = run(
        &scratch,
        json!({
            "maxByteRatio": 0.9,
            "pages": (1..=8).map(|p| json!({
                "pageNumber": p,
                "replacement": replacement_path,
                "replacementPageNumber": 1,
            })).collect::<Vec<_>>(),
        }),
    );
    assert!(
        replace_output.status.success(),
        "{}",
        String::from_utf8_lossy(&replace_output.stderr)
    );
    let replace_report: Value = serde_json::from_slice(&replace_output.stdout).unwrap();
    let replace_outcomes: Vec<&str> = replace_report["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        replace_outcomes,
        vec![
            "replaced",
            "visible-text",
            "visible-drawing",
            "form-xobject",
            "no-images",
            "tagged-content",
            "optional-content",
            "unsupported-text",
        ]
    );

    // Rejects --output
    let bad = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(["classify-page-images", "--input"])
        .arg(&source_path)
        .arg("--output")
        .arg(scratch.path("nope.json"))
        .output()
        .unwrap();
    assert!(!bad.status.success());
    let err: Value = serde_json::from_slice(&bad.stderr).unwrap();
    assert_eq!(err["code"], "invalid-request");
}
