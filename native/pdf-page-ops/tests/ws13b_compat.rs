#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::{dictionary, Document, Object, Stream};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const MODIFIED_AT: &str = "D:20261202000000Z";

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("evb-ws13b-{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cli {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn print_layout(input: &Path, output: &Path, orientation: &str) {
    run_cli(&[
        "print-layout",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--view-mode",
        "single",
        "--orientation",
        orientation,
    ]);
}

fn parse_annotations(pdf: &Path, sidecar: &Path) -> Vec<Value> {
    run_cli(&[
        "parse-annotations",
        "--input",
        pdf.to_str().unwrap(),
        "--output",
        sidecar.to_str().unwrap(),
        "--modified-at",
        MODIFIED_AT,
    ]);
    fs::read_to_string(sidecar)
        .unwrap()
        .lines()
        .skip(1)
        .flat_map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["entries"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect()
}

fn pdftotext(pdf: &Path) -> String {
    let output = Command::new(external_tool::tool_path(
        "PDFTOTEXT_PATH",
        "poppler",
        "pdftotext",
    ))
    .arg(pdf)
    .arg("-")
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "pdftotext failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct PpmStats {
    bbox: (usize, usize, usize, usize),
    colors: BTreeSet<(u8, u8, u8)>,
}

fn render_ppm_stats(pdf: &Path) -> PpmStats {
    let output = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args([
        "-r",
        "150",
        "-f",
        "1",
        "-l",
        "1",
        "-aa",
        "no",
        "-aaVector",
        "no",
        "-singlefile",
    ])
    .arg(pdf)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "pdftoppm failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data = output.stdout;
    let mut idx = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 {
        while data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if data[idx] == b'#' {
            while data[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        let start = idx;
        while !data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        tokens.push(std::str::from_utf8(&data[start..idx]).unwrap().to_string());
    }
    assert_eq!(tokens[0], "P6");
    let width: usize = tokens[1].parse().unwrap();
    let height: usize = tokens[2].parse().unwrap();
    let pixels = &data[idx + 1..];
    assert_eq!(pixels.len(), width * height * 3);

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0usize, 0usize);
    let mut colors = BTreeSet::new();
    for y in 0..height {
        for x in 0..width {
            let offset = (y * width + x) * 3;
            let rgb = (pixels[offset], pixels[offset + 1], pixels[offset + 2]);
            if rgb != (255, 255, 255) {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                colors.insert(rgb);
            }
        }
    }
    assert!(
        !colors.is_empty(),
        "expected non-white ink on rendered page for {}",
        pdf.display()
    );
    PpmStats {
        bbox: (min_x, min_y, max_x, max_y),
        colors,
    }
}

fn helv_font_dict() -> lopdf::Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }
}

fn write_pdf_with_annots(
    path: &Path,
    page_rotation: Option<i64>,
    build_annots: impl FnOnce(&mut Document) -> Vec<Object>,
) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let font_id = doc.add_object(helv_font_dict());
    let annots = build_annots(&mut doc);
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
        "Resources" => dictionary! {},
        "Contents" => content_id,
        "Annots" => annots,
    };
    if let Some(rotate) = page_rotation {
        page_dict.set("Rotate", rotate);
    }
    let page_id = doc.add_object(page_dict);
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => dictionary! {
            "Fields" => Vec::<Object>::new(),
            "DR" => dictionary! {
                "Font" => dictionary! {
                    "Helv" => font_id,
                },
            },
        },
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn first_annot_dict(doc: &Document) -> &lopdf::Dictionary {
    let page_id = *doc.get_pages().get(&1).unwrap();
    let page = doc.get_dictionary(page_id).unwrap();
    let annots = page.get(b"Annots").unwrap().as_array().unwrap();
    doc.dereference(&annots[0]).unwrap().1.as_dict().unwrap()
}

fn read_rect_f64(doc: &Document, dict: &lopdf::Dictionary, key: &[u8]) -> [f64; 4] {
    let arr = doc
        .dereference(dict.get(key).unwrap())
        .unwrap()
        .1
        .as_array()
        .unwrap();
    let num = |obj: &Object| match doc.dereference(obj).unwrap().1 {
        Object::Integer(v) => *v as f64,
        Object::Real(v) => f64::from(*v),
        other => panic!("expected number, got {other:?}"),
    };
    [num(&arr[0]), num(&arr[1]), num(&arr[2]), num(&arr[3])]
}

fn first_annot_ap_stream<'a>(doc: &'a Document, annot: &'a lopdf::Dictionary) -> &'a Stream {
    let ap = doc
        .dereference(annot.get(b"AP").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    doc.dereference(ap.get(b"N").unwrap())
        .unwrap()
        .1
        .as_stream()
        .unwrap()
}

#[test]
fn l60_step2_free_callout_two_vertices_outside_rect_renders_and_expands_bounds() {
    let temp = TempDir::new("callout-2v");
    let callout_in = temp.path("free-callout.pdf");
    let plain_in = temp.path("free-plain.pdf");
    let callout_auto = temp.path("free-callout.auto.pdf");
    let plain_auto = temp.path("free-plain.auto.pdf");
    let callout_composed = temp.path("free-callout.portrait.pdf");
    let plain_composed = temp.path("free-plain.portrait.pdf");

    write_pdf_with_annots(&callout_in, None, |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 60.into(), 200.into(), 105.into()],
            "F" => 4,
            "NM" => Object::string_literal("free-callout"),
            "Contents" => Object::string_literal("Example Text"),
            "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
            "IT" => "FreeTextCallout",
            "CL" => vec![27.into(), 35.into(), 40.into(), 60.into()],
            "LE" => "OpenArrow",
        });
        vec![annot.into()]
    });
    write_pdf_with_annots(&plain_in, None, |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 60.into(), 200.into(), 105.into()],
            "F" => 4,
            "NM" => Object::string_literal("free-plain"),
            "Contents" => Object::string_literal("Example Text"),
            "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
        });
        vec![annot.into()]
    });

    let source_bytes_before = fs::read(&callout_in).unwrap();
    print_layout(&callout_in, &callout_auto, "auto");
    print_layout(&plain_in, &plain_auto, "auto");
    print_layout(&callout_in, &callout_composed, "portrait");
    print_layout(&plain_in, &plain_composed, "portrait");

    // Source PDF remains completely untouched.
    assert_eq!(fs::read(&callout_in).unwrap(), source_bytes_before);

    // Inspect Auto output annotation Rect, AP BBox, and content stream ordering.
    let auto_doc = Document::load(&callout_auto).unwrap();
    let annot = first_annot_dict(&auto_doc);
    let print_rect = read_rect_f64(&auto_doc, annot, b"Rect");
    let ap_stream = first_annot_ap_stream(&auto_doc, annot);
    let ap_bbox = read_rect_f64(&auto_doc, &ap_stream.dict, b"BBox");
    assert_eq!(print_rect, ap_bbox, "print Rect and AP BBox must match 1:1");
    assert!(
        print_rect[0] < 27.0 && print_rect[1] < 35.0,
        "expanded Rect/BBox must include callout tip (27, 35) and OpenArrow: {print_rect:?}"
    );
    assert_eq!(print_rect[2], 200.0);
    assert_eq!(print_rect[3], 105.0);

    let ap_content = String::from_utf8(ap_stream.decompressed_content().unwrap()).unwrap();
    let callout_pos = ap_content
        .find("27 35 m\n40 60 l\nS\n")
        .expect("callout polyline missing from AP stream");
    let text_pos = ap_content
        .find("1 0 0 1 40 60 cm 0 0 160 45 re W n BT")
        .expect("text must stay anchored to original Rect [40 60 200 105]");
    assert!(
        callout_pos < text_pos,
        "callout must be drawn before text and outside inner text clip"
    );

    // Rendered pixels must include the callout extending left and down past the text box.
    let callout_auto_ppm = render_ppm_stats(&callout_auto);
    let plain_auto_ppm = render_ppm_stats(&plain_auto);
    assert!(
        callout_auto_ppm.bbox.0 + 15 < plain_auto_ppm.bbox.0
            && callout_auto_ppm.bbox.3 > plain_auto_ppm.bbox.3 + 25,
        "Auto callout ink {:?} must extend left/down beyond plain text {:?}",
        callout_auto_ppm.bbox,
        plain_auto_ppm.bbox
    );

    let callout_comp_ppm = render_ppm_stats(&callout_composed);
    let plain_comp_ppm = render_ppm_stats(&plain_composed);
    assert!(
        callout_comp_ppm.bbox.0 + 10 < plain_comp_ppm.bbox.0
            && callout_comp_ppm.bbox.3 > plain_comp_ppm.bbox.3 + 20,
        "Composed callout ink {:?} must extend left/down beyond plain text {:?}",
        callout_comp_ppm.bbox,
        plain_comp_ppm.bbox
    );

    assert_eq!(pdftotext(&callout_auto), "Example Text");
    assert_eq!(pdftotext(&callout_composed), "Example Text");
}

#[test]
fn l60_step2_three_vertex_knee_border_rd_dash_and_closed_arrow() {
    let temp = TempDir::new("callout-3v");
    let input = temp.path("knee.pdf");
    let auto_out = temp.path("knee.auto.pdf");
    let composed_out = temp.path("knee.portrait.pdf");

    write_pdf_with_annots(&input, None, |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 60.into(), 200.into(), 120.into()],
            "RD" => vec![12.into(), 10.into(), 4.into(), 7.into()],
            "F" => 4,
            "Contents" => Object::string_literal("Knee Label"),
            "DA" => Object::string_literal("/Helv 14 Tf 0 0 1 RG 0 g"),
            "C" => vec![1.into(), 1.into(), 0.8.into()],
            "BS" => dictionary! {
                "W" => 2,
                "S" => "D",
                "D" => vec![4.into(), 2.into()],
            },
            "IT" => "FreeTextCallout",
            "CL" => vec![18.into(), 30.into(), 30.into(), 90.into(), 52.into(), 90.into()],
            "LE" => "ClosedArrow",
        });
        vec![annot.into()]
    });

    print_layout(&input, &auto_out, "auto");
    print_layout(&input, &composed_out, "portrait");

    let auto_doc = Document::load(&auto_out).unwrap();
    let annot = first_annot_dict(&auto_doc);
    let print_rect = read_rect_f64(&auto_doc, annot, b"Rect");
    let ap_stream = first_annot_ap_stream(&auto_doc, annot);
    let ap_bbox = read_rect_f64(&auto_doc, &ap_stream.dict, b"BBox");
    assert_eq!(print_rect, ap_bbox);
    assert!(print_rect[0] < 18.0 && print_rect[1] < 30.0);

    let ap_content = String::from_utf8(ap_stream.decompressed_content().unwrap()).unwrap();
    assert!(
        ap_content.contains("0 0 1 RG 2 w 0 J 1 j\n[4 2] 0 d\n"),
        "callout must inherit stroke color, width and dash: {ap_content}"
    );
    assert!(
        ap_content.contains("18 30 m\n30 90 l\n52 90 l\nS\n"),
        "3-vertex knee polyline missing: {ap_content}"
    );
    assert!(
        ap_content.contains("h\nS\n"),
        "ClosedArrow ending missing: {ap_content}"
    );
    // Text box is inset by RD [12 10 4 7] + border width 2 => [14 12 6 9],
    // leaving 54..194 (width 140) x 72..111 (height 39).
    assert!(
        ap_content.contains("1 0 0 1 54 72 cm 0 0 140 39 re W n BT"),
        "inner text clip must stay anchored to source Rect less RD and border: {ap_content}"
    );

    let stats = render_ppm_stats(&composed_out);
    assert!(
        stats
            .colors
            .iter()
            .any(|&(r, g, b)| b > 200 && r < 40 && g < 40),
        "expected blue callout/border stroke pixels in {:?}",
        stats.colors
    );
    assert!(
        stats
            .colors
            .iter()
            .any(|&(r, g, b)| r > 240 && g > 240 && b > 180 && b < 220),
        "expected yellow box background pixels in {:?}",
        stats.colors
    );
    assert_eq!(pdftotext(&composed_out), "Knee Label");
}

#[test]
fn l60_step2_rotated_page_callout_and_invalid_cl_handling() {
    let temp = TempDir::new("callout-rot-invalid");
    let rot_callout = temp.path("rot-callout.pdf");
    let rot_plain = temp.path("rot-plain.pdf");
    let rot_callout_comp = temp.path("rot-callout.portrait.pdf");
    let rot_plain_comp = temp.path("rot-plain.portrait.pdf");

    write_pdf_with_annots(&rot_callout, Some(90), |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 60.into(), 200.into(), 105.into()],
            "F" => 4,
            "Contents" => Object::string_literal("Rotated Callout"),
            "DA" => Object::string_literal("/Helv 14 Tf 0 g"),
            "IT" => "FreeTextCallout",
            "CL" => vec![27.into(), 35.into(), 40.into(), 60.into()],
            "LE" => "OpenArrow",
        });
        vec![annot.into()]
    });
    write_pdf_with_annots(&rot_plain, Some(90), |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 60.into(), 200.into(), 105.into()],
            "F" => 4,
            "Contents" => Object::string_literal("Rotated Callout"),
            "DA" => Object::string_literal("/Helv 14 Tf 0 g"),
        });
        vec![annot.into()]
    });

    print_layout(&rot_callout, &rot_callout_comp, "portrait");
    print_layout(&rot_plain, &rot_plain_comp, "portrait");
    let rot_callout_ppm = render_ppm_stats(&rot_callout_comp);
    let rot_plain_ppm = render_ppm_stats(&rot_plain_comp);
    // On a 90° clockwise rotated page, decreasing PDF y (60 -> 35) moves left
    // and decreasing PDF x (40 -> 27) moves up on the rendered sheet.
    assert!(
        rot_callout_ppm.bbox.0 + 15 < rot_plain_ppm.bbox.0
            || rot_callout_ppm.bbox.1 + 10 < rot_plain_ppm.bbox.1,
        "rotated callout ink {:?} must extend past plain text {:?}",
        rot_callout_ppm.bbox,
        rot_plain_ppm.bbox
    );
    assert_eq!(pdftotext(&rot_callout_comp), "Rotated Callout");

    // Malformed /CL variants (wrong length, non-number, non-finite) are safely ignored.
    for (tag, bad_cl) in [
        ("two-nums", vec![Object::Integer(10), Object::Integer(20)]),
        (
            "five-nums",
            vec![10.into(), 20.into(), 30.into(), 40.into(), 50.into()],
        ),
        (
            "eight-nums",
            vec![
                10.into(),
                20.into(),
                30.into(),
                40.into(),
                50.into(),
                60.into(),
                70.into(),
                80.into(),
            ],
        ),
        (
            "non-number",
            vec![
                10.into(),
                20.into(),
                Object::string_literal("bad"),
                40.into(),
            ],
        ),
        (
            "null-element",
            vec![10.into(), 20.into(), Object::Null, 40.into()],
        ),
    ] {
        let bad_in = temp.path(&format!("bad-{tag}.pdf"));
        let bad_auto = temp.path(&format!("bad-{tag}.auto.pdf"));
        write_pdf_with_annots(&bad_in, None, |doc| {
            let annot = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => vec![40.into(), 60.into(), 200.into(), 105.into()],
                "F" => 4,
                "Contents" => Object::string_literal("Still Renders"),
                "DA" => Object::string_literal("/Helv 14 Tf 0 g"),
                "CL" => bad_cl,
                "LE" => "OpenArrow",
            });
            vec![annot.into()]
        });
        print_layout(&bad_in, &bad_auto, "auto");
        let doc = Document::load(&bad_auto).unwrap();
        let annot = first_annot_dict(&doc);
        assert_eq!(
            read_rect_f64(&doc, annot, b"Rect"),
            [40.0, 60.0, 200.0, 105.0],
            "malformed /CL ({tag}) must not expand Rect"
        );
        assert_eq!(pdftotext(&bad_auto), "Still Renders");
    }
}

#[test]
fn l61_free_rich_no_contents_and_null_contents_render_in_auto_and_composed() {
    let temp = TempDir::new("rich-no-contents");
    let rc_markup = r#"<body xmlns="http://www.w3.org/1999/xhtml"><p><b>Rich only</b></p></body>"#;

    for (tag, contents_null) in [("absent", false), ("null", true)] {
        let input = temp.path(&format!("free-rich-{tag}.pdf"));
        let auto_out = temp.path(&format!("free-rich-{tag}.auto.pdf"));
        let composed_out = temp.path(&format!("free-rich-{tag}.portrait.pdf"));
        let sidecar = temp.path(&format!("free-rich-{tag}.jsonl"));

        write_pdf_with_annots(&input, None, |doc| {
            let mut annot_dict = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => vec![20.into(), 40.into(), 220.into(), 150.into()],
                "F" => 4,
                "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
                "RC" => Object::string_literal(rc_markup),
            };
            if contents_null {
                annot_dict.set("Contents", Object::Null);
            }
            vec![doc.add_object(annot_dict).into()]
        });

        let original_bytes = fs::read(&input).unwrap();
        print_layout(&input, &auto_out, "auto");
        print_layout(&input, &composed_out, "portrait");

        // Original PDF stays byte-identical and editor foreign policy is preserved
        // for rich-only annotations without /Contents.
        assert_eq!(fs::read(&input).unwrap(), original_bytes);
        if !contents_null {
            let parsed = parse_annotations(&input, &sidecar);
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0]["kind"], "foreign");
            assert_eq!(parsed[0]["subtype"], "FreeText");
        }

        assert_eq!(pdftotext(&auto_out), "Rich only");
        assert_eq!(pdftotext(&composed_out), "Rich only");
        let _ = render_ppm_stats(&auto_out);
        let _ = render_ppm_stats(&composed_out);
    }
}

#[test]
fn l61_rich_text_entities_paragraphs_br_and_style_script_suppression() {
    let temp = TempDir::new("rich-entities");
    let input = temp.path("rich-entities.pdf");
    let auto_out = temp.path("rich-entities.auto.pdf");
    let composed_out = temp.path("rich-entities.portrait.pdf");

    let rc = concat!(
        r#"<?xml version="1.0"?>"#,
        r#"<body xmlns="http://www.w3.org/1999/xhtml">"#,
        r#"<style>p { color: red; }</style>"#,
        r#"<script>alert(1)</script>"#,
        r#"<p>Alpha &amp; Beta &lt; Gamma &gt; Delta</p>"#,
        r#"<p>&quot;Quote&quot; &apos;Apos&apos; &#65;&#x42;<br/>Line 3<br>Line 4</p>"#,
        r#"<div>Final</div>"#,
        r#"</body>"#,
    );

    write_pdf_with_annots(&input, None, |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![15.into(), 15.into(), 225.into(), 165.into()],
            "F" => 4,
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "RC" => Object::string_literal(rc),
        });
        vec![annot.into()]
    });

    print_layout(&input, &auto_out, "auto");
    print_layout(&input, &composed_out, "portrait");

    for out in [&auto_out, &composed_out] {
        let extracted = pdftotext(out);
        assert!(
            extracted.contains("Alpha & Beta < Gamma > Delta"),
            "expected decoded entities in {extracted:?}"
        );
        assert!(
            extracted.contains("\"Quote\" 'Apos' AB"),
            "expected decoded quotes and numeric refs in {extracted:?}"
        );
        assert!(
            extracted.contains("Line 3")
                && extracted.contains("Line 4")
                && extracted.contains("Final"),
            "expected br and block breaks in {extracted:?}"
        );
        assert!(
            !extracted.contains("color: red") && !extracted.contains("alert"),
            "style/script content leaked into {extracted:?}"
        );
    }
}

#[test]
fn l61_empty_contents_blank_and_malformed_rc_add_no_auto_ap_and_preserve_ca_bm() {
    let temp = TempDir::new("no-auto-ap");
    let deep_rc = format!("{}ok{}", "<div>".repeat(65), "</div>".repeat(65));
    let oversized_rc = format!("<body><p>{}</p></body>", "a".repeat(65 * 1024));

    let cases: Vec<(&str, Option<Object>, Option<&str>)> = vec![
        (
            "explicit-empty-contents",
            Some(Object::string_literal("")),
            Some("<body><p>Must Not Fallback</p></body>"),
        ),
        ("blank-rc", None, Some("<body><p>   \n\t </p></body>")),
        (
            "dtd-xxe",
            None,
            Some(
                r#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><body><p>&xxe;</p></body>"#,
            ),
        ),
        (
            "entity-decl",
            None,
            Some(r#"<!ENTITY a "b"><body><p>hi</p></body>"#),
        ),
        ("deep-nesting", None, Some(deep_rc.as_str())),
        ("oversized", None, Some(oversized_rc.as_str())),
        (
            "malformed-markup",
            None,
            Some("<body><p><b>unclosed</body>"),
        ),
    ];

    for (tag, contents, rc) in cases {
        // 1. Standalone Auto print must be a no-op (writes nothing / leaves input unchanged).
        let solo_in = temp.path(&format!("solo-{tag}.pdf"));
        let solo_out = temp.path(&format!("solo-{tag}.auto.pdf"));
        write_pdf_with_annots(&solo_in, None, |doc| {
            let mut annot = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => vec![20.into(), 40.into(), 220.into(), 150.into()],
                "F" => 4,
                "CA" => 0.5,
                "BM" => "Multiply",
                "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
            };
            if let Some(c) = contents.clone() {
                annot.set("Contents", c);
            }
            if let Some(rc) = rc {
                annot.set("RC", Object::string_literal(rc));
            }
            vec![doc.add_object(annot).into()]
        });
        let solo_before = fs::read(&solo_in).unwrap();
        print_layout(&solo_in, &solo_out, "auto");
        assert!(
            !solo_out.exists(),
            "Auto mode must be a no-op (no incremental revision) for {tag}"
        );
        assert_eq!(fs::read(&solo_in).unwrap(), solo_before);

        // 2. When another annotation on the page DOES trigger an incremental Auto
        // revision, the FreeText itself must still gain no /AP, keep /CA & /BM,
        // and not fall through to a generic rectangle.
        let paired_in = temp.path(&format!("paired-{tag}.pdf"));
        let paired_out = temp.path(&format!("paired-{tag}.auto.pdf"));
        write_pdf_with_annots(&paired_in, None, |doc| {
            let mut ft = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => vec![20.into(), 40.into(), 220.into(), 150.into()],
                "F" => 4,
                "CA" => 0.5,
                "BM" => "Multiply",
                "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
            };
            if let Some(c) = contents {
                ft.set("Contents", c);
            }
            if let Some(rc) = rc {
                ft.set("RC", Object::string_literal(rc));
            }
            let square = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Square",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "F" => 4,
                "C" => vec![1.into(), 0.into(), 0.into()],
                "BS" => dictionary! { "W" => 2 },
            };
            vec![doc.add_object(ft).into(), doc.add_object(square).into()]
        });
        print_layout(&paired_in, &paired_out, "auto");
        let out_doc = Document::load(&paired_out).unwrap();
        let ft = first_annot_dict(&out_doc);
        assert!(
            !ft.has(b"AP"),
            "FreeText ({tag}) must not receive a synthesized /AP in Auto mode"
        );
        assert!(
            ft.has(b"CA") && ft.has(b"BM"),
            "FreeText ({tag}) must preserve /CA and /BM when skipped in Auto mode"
        );
    }
}

#[test]
fn l61_composed_frame_only_control_and_producer_ap_preservation() {
    let temp = TempDir::new("composed-frame-and-producer-ap");

    // 1. Frame-only FreeText (empty Contents, visible fill + border):
    //    Auto mode skips AP, Composed print still draws the visible frame.
    let frame_in = temp.path("frame-only.pdf");
    let frame_auto = temp.path("frame-only.auto.pdf");
    let frame_composed = temp.path("frame-only.portrait.pdf");
    write_pdf_with_annots(&frame_in, None, |doc| {
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![30.into(), 40.into(), 190.into(), 110.into()],
            "F" => 4,
            "Contents" => Object::string_literal(""),
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 1 RG 0 g"),
            "C" => vec![1.into(), 0.85.into(), 0.into()],
            "BS" => dictionary! { "W" => 3 },
        });
        vec![annot.into()]
    });

    print_layout(&frame_in, &frame_auto, "auto");
    assert!(
        !frame_auto.exists(),
        "Auto mode must not synthesize AP for empty-text FreeText"
    );
    print_layout(&frame_in, &frame_composed, "portrait");
    let frame_stats = render_ppm_stats(&frame_composed);
    assert!(
        frame_stats
            .colors
            .iter()
            .any(|&(r, g, b)| r > 240 && g > 200 && b < 30),
        "Composed print must draw visible background for frame-only FreeText: {:?}",
        frame_stats.colors
    );
    assert!(
        frame_stats
            .colors
            .iter()
            .any(|&(r, g, b)| b > 200 && r < 40 && g < 40),
        "Composed print must draw visible border for frame-only FreeText: {:?}",
        frame_stats.colors
    );

    // 2. Usable producer /AP stream is preserved in both Auto and Composed modes.
    let ap_in = temp.path("producer-ap.pdf");
    let ap_auto = temp.path("producer-ap.auto.pdf");
    let ap_composed = temp.path("producer-ap.portrait.pdf");
    write_pdf_with_annots(&ap_in, None, |doc| {
        let ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 80.into(), 40.into()],
                "Resources" => dictionary! {},
            },
            b"1 0 0 rg 0 0 80 40 re f".to_vec(),
        ));
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![40.into(), 50.into(), 120.into(), 90.into()],
            "F" => 4,
            "RC" => Object::string_literal("<body><p>Ignored when AP exists</p></body>"),
            "AP" => dictionary! { "N" => ap },
        });
        vec![annot.into()]
    });

    print_layout(&ap_in, &ap_auto, "auto");
    assert!(
        !ap_auto.exists(),
        "Auto mode must preserve usable producer /AP without rewriting"
    );
    print_layout(&ap_in, &ap_composed, "portrait");
    let ap_stats = render_ppm_stats(&ap_composed);
    assert!(
        ap_stats
            .colors
            .iter()
            .any(|&(r, g, b)| r > 220 && g < 30 && b < 30),
        "Composed print must preserve producer /AP red fill: {:?}",
        ap_stats.colors
    );
}
