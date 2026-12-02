#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::{dictionary, Document, Object, Stream};
use serde_json::{json, Value};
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
            std::env::temp_dir().join(format!("evb-ws13a-{prefix}-{}-{id}", std::process::id()));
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

fn append_mutations(input: &Path, output: &Path, mutations: &Value) {
    fs::copy(input, output).unwrap();
    let json_path = output.with_extension("mutations.json");
    fs::write(&json_path, serde_json::to_vec(mutations).unwrap()).unwrap();
    run_cli(&[
        "save-mutations",
        "--append",
        "--input",
        output.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--mutations-file",
        json_path.to_str().unwrap(),
        "--modified-at",
        MODIFIED_AT,
    ]);
}

fn pdffonts(pdf: &Path) -> Vec<String> {
    let output = Command::new(external_tool::tool_path(
        "PDFFONTS_PATH",
        "poppler",
        "pdffonts",
    ))
    .arg(pdf)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "pdffonts failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .skip(2)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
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

fn write_free_text_pdf(
    path: &Path,
    rect: [f32; 4],
    da: Option<&[u8]>,
    contents: Object,
    font_resource_name: Option<&str>,
    font_dict: Option<lopdf::Dictionary>,
    extra: impl FnOnce(&mut lopdf::Dictionary),
) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let mut annot = dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![rect[0].into(), rect[1].into(), rect[2].into(), rect[3].into()],
        "F" => 4,
        "NM" => Object::string_literal("ws13a"),
        "Contents" => contents,
    };
    if let Some(da_bytes) = da {
        annot.set("DA", Object::string_literal(da_bytes.to_vec()));
    }
    extra(&mut annot);
    let annot_id = doc.add_object(annot);
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Annots" => vec![Object::Reference(annot_id)],
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Count" => 1,
            "Kids" => vec![Object::Reference(page_id)],
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
            "Resources" => dictionary! {},
        },
    );
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    if let (Some(res_name), Some(font)) = (font_resource_name, font_dict) {
        let font_id = doc.add_object(font);
        catalog.set(
            "AcroForm",
            dictionary! {
                "Fields" => Vec::<Object>::new(),
                "DR" => dictionary! {
                    "Font" => dictionary! {
                        res_name => font_id,
                    },
                },
            },
        );
    }
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn standard_type1(base_font: &str, encoding: &str) -> lopdf::Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => base_font,
        "Encoding" => encoding,
    }
}

fn utf16be_object(text: &str) -> Object {
    let mut bytes = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    Object::String(bytes, lopdf::StringFormat::Hexadecimal)
}

fn synthesized_ap_content(pdf: &Path) -> String {
    let doc = Document::load(pdf).unwrap();
    let page_id = doc.page_iter().next().unwrap();
    let annots = doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    let annot_id = annots[0].as_reference().unwrap();
    let ap_n = doc
        .get_dictionary(annot_id)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    let stream = doc.get_object(ap_n).unwrap().as_stream().unwrap();
    let bytes = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    String::from_utf8_lossy(&bytes).into_owned()
}

fn first_annot_da(pdf: &Path) -> Vec<u8> {
    let doc = Document::load(pdf).unwrap();
    let page_id = doc.page_iter().next().unwrap();
    let annots = doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    let annot_id = annots[0].as_reference().unwrap();
    doc.get_dictionary(annot_id)
        .unwrap()
        .get(b"DA")
        .unwrap()
        .as_str()
        .unwrap()
        .to_vec()
}

#[test]
fn l58_default_appearance_parses_prints_and_patches_comments_escapes_dense_and_cs_sc() {
    let dir = TempDir::new("l58");
    let cases: [(&str, &[u8]); 5] = [
        ("free-plain-token", b"/Courier-Bold 16 Tf .8 0 .2 rg"),
        (
            "free-comment-token",
            b"/Courier-Bold 16 Tf .8 0 .2 rg % /Missing 40 Tf 0 1 0 rg\n",
        ),
        ("free-escaped-font", b"/Courier#2DBold 16 Tf .8 0 .2 rg"),
        (
            "free-dense-token",
            b"/Courier-Bold 16 Tf/DeviceRGB cs .8 0 .2 sc",
        ),
        (
            "free-device-sc",
            b"/Courier-Bold 16 Tf 0 1 0 rg /DeviceRGB cs .8 0 .2 sc",
        ),
    ];

    let mut reference_bbox = None;
    for (name, da) in cases {
        let src = dir.path(&format!("{name}.pdf"));
        write_free_text_pdf(
            &src,
            [20.0, 40.0, 220.0, 150.0],
            Some(da),
            Object::string_literal("Example Text"),
            Some("Courier-Bold"),
            Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
            |_| {},
        );

        let entries = parse_annotations(&src, &dir.path(&format!("{name}.jsonl")));
        assert_eq!(entries[0]["kind"], "text-box", "{name}: {entries:?}");
        assert_eq!(entries[0]["fontSize"], 16.0, "{name}");
        assert_eq!(entries[0]["color"], "#cc0033", "{name}");

        let auto_pdf = dir.path(&format!("{name}.auto.pdf"));
        let port_pdf = dir.path(&format!("{name}.portrait.pdf"));
        print_layout(&src, &auto_pdf, "auto");
        print_layout(&src, &port_pdf, "portrait");

        for printed in [&auto_pdf, &port_pdf] {
            let fonts = pdffonts(printed);
            assert_eq!(fonts.len(), 1, "{name}: {fonts:?}");
            assert!(
                fonts[0].starts_with("Courier-Bold") && fonts[0].contains("Type 1"),
                "{name}: {fonts:?}"
            );
            assert_eq!(pdftotext(printed), "Example Text", "{name}");
        }

        let stats = render_ppm_stats(&port_pdf);
        assert!(
            stats.colors.contains(&(204, 0, 51)),
            "{name}: expected #cc0033 ink, got {:?}",
            stats.colors
        );
        match reference_bbox {
            None => reference_bbox = Some(stats.bbox),
            Some(expected) => assert_eq!(
                stats.bbox, expected,
                "{name} ink bbox differed from free-plain-token"
            ),
        }

        // Text-only edit with the same canonical color keeps source DA semantics,
        // comments, raw escaped names, and dense cs/sc instructions.
        let edited_same = dir.path(&format!("{name}.edited-same.pdf"));
        let annot_id = format!(
            "{} {} R",
            entries[0]["objectNumber"].as_u64().unwrap(),
            entries[0]["generationNumber"].as_u64().unwrap()
        );
        append_mutations(
            &src,
            &edited_same,
            &json!({
                "textBoxes": [{
                    "pageIndex": 0,
                    "stableKey": name,
                    "annotationId": annot_id,
                    "text": "Edited Text",
                    "rect": [20.0, 40.0, 220.0, 150.0],
                    "rotation": 0,
                    "fontSize": 16.0,
                    "color": [204, 0, 51],
                }]
            }),
        );
        let saved_da = first_annot_da(&edited_same);
        assert_eq!(
            saved_da, da,
            "{name}: text-only same-color edit should preserve source DA"
        );
        let reopened = parse_annotations(&edited_same, &dir.path(&format!("{name}.reopen.jsonl")));
        assert_eq!(reopened[0]["kind"], "text-box", "{name}");
        assert_eq!(reopened[0]["fontSize"], 16.0, "{name}");
        assert_eq!(reopened[0]["color"], "#cc0033", "{name}");
        assert_eq!(reopened[0]["text"], "Edited Text", "{name}");

        // Explicit recolor appends RGB on a fresh line so trailing comments
        // cannot consume it, while preserving comments and raw escaped names.
        let edited_recolor = dir.path(&format!("{name}.recolor.pdf"));
        append_mutations(
            &src,
            &edited_recolor,
            &json!({
                "textBoxes": [{
                    "pageIndex": 0,
                    "stableKey": name,
                    "annotationId": annot_id,
                    "text": "Recolored Text",
                    "rect": [20.0, 40.0, 220.0, 150.0],
                    "rotation": 0,
                    "fontSize": 18.0,
                    "color": [17, 34, 204],
                }]
            }),
        );
        let recolor_da = String::from_utf8_lossy(&first_annot_da(&edited_recolor)).into_owned();
        if name == "free-escaped-font" {
            assert!(recolor_da.contains("/Courier#2DBold 18 Tf"), "{recolor_da}");
        }
        if name == "free-comment-token" {
            assert!(
                recolor_da.contains("% /Missing 40 Tf 0 1 0 rg"),
                "{recolor_da}"
            );
        }
        let reopened =
            parse_annotations(&edited_recolor, &dir.path(&format!("{name}.recolor.jsonl")));
        assert_eq!(reopened[0]["fontSize"], 18.0, "{name}: {recolor_da}");
        assert_eq!(reopened[0]["color"], "#1122cc", "{name}: {recolor_da}");
    }

    // Uppercase stroke-space control: independent CS/SC stroke and cs/sc fill.
    let stroke_pdf = dir.path("free-stroke-space.pdf");
    write_free_text_pdf(
        &stroke_pdf,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 16 Tf /DeviceRGB CS 0 0 1 SC /DeviceRGB cs .8 0 .2 sc % note"),
        Object::string_literal("Stroke Control"),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |annot| {
            annot.set("BS", dictionary! { "W" => 3 });
        },
    );
    let stroke_port = dir.path("free-stroke-space.portrait.pdf");
    print_layout(&stroke_pdf, &stroke_port, "portrait");
    let stroke_stats = render_ppm_stats(&stroke_port);
    assert!(
        stroke_stats.colors.contains(&(0, 0, 255)),
        "expected blue border from /DeviceRGB CS 0 0 1 SC, got {:?}",
        stroke_stats.colors
    );
    assert!(
        stroke_stats.colors.contains(&(204, 0, 51)),
        "expected crimson text from /DeviceRGB cs .8 0 .2 sc, got {:?}",
        stroke_stats.colors
    );
    let entries = parse_annotations(&stroke_pdf, &dir.path("free-stroke-space.jsonl"));
    assert_eq!(entries[0]["color"], "#cc0033");
    assert_eq!(entries[0]["frame"]["borderColor"], "#0000ff");
    let stroke_edited = dir.path("free-stroke-space.edited.pdf");
    let annot_id = format!(
        "{} {} R",
        entries[0]["objectNumber"].as_u64().unwrap(),
        entries[0]["generationNumber"].as_u64().unwrap()
    );
    append_mutations(
        &stroke_pdf,
        &stroke_edited,
        &json!({
            "textBoxes": [{
                "pageIndex": 0,
                "stableKey": "stroke-control",
                "annotationId": annot_id,
                "text": "Stroke Control Edited",
                "rect": [20.0, 40.0, 220.0, 150.0],
                "rotation": 0,
                "fontSize": 16.0,
                "color": [0, 128, 0],
            }]
        }),
    );
    let edited_da = String::from_utf8_lossy(&first_annot_da(&stroke_edited)).into_owned();
    assert!(
        !edited_da.contains(" RG"),
        "existing CS/SC stroke must not trigger a duplicate RG append: {edited_da}"
    );
    assert!(edited_da.contains("% note\n"), "{edited_da}");
    let reopened = parse_annotations(&stroke_edited, &dir.path("free-stroke-space.reopen.jsonl"));
    assert_eq!(reopened[0]["color"], "#008000");
    assert_eq!(reopened[0]["frame"]["borderColor"], "#0000ff");
}

#[test]
fn l59_winansi_type1_and_nonconstant_widths_encode_single_byte_and_fallback_for_non_winansi() {
    let dir = TempDir::new("l59");

    // 1. ASCII vs Latin WinAnsi vs Multilingual controls
    let ascii = dir.path("free-ascii-font.pdf");
    let latin = dir.path("free-latin-font.pdf");
    let multi = dir.path("free-multilingual-font.pdf");
    let mixed = dir.path("free-mixed-unencodable.pdf");

    write_free_text_pdf(
        &ascii,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 16 Tf 0 g"),
        Object::string_literal("Cafe office"),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |_| {},
    );
    write_free_text_pdf(
        &latin,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 16 Tf 0 g"),
        Object::string_literal(b"Caf\xe9 office".to_vec()),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |_| {},
    );
    write_free_text_pdf(
        &multi,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 16 Tf 0 g"),
        utf16be_object("office café | مرحبا بالعالم | नमस्ते | 日本"),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |_| {},
    );
    write_free_text_pdf(
        &mixed,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 16 Tf 0 g"),
        utf16be_object("Café 日"),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |_| {},
    );

    let ascii_port = dir.path("ascii.portrait.pdf");
    let latin_auto = dir.path("latin.auto.pdf");
    let latin_port = dir.path("latin.portrait.pdf");
    let multi_port = dir.path("multi.portrait.pdf");
    let mixed_port = dir.path("mixed.portrait.pdf");

    print_layout(&ascii, &ascii_port, "portrait");
    print_layout(&latin, &latin_auto, "auto");
    print_layout(&latin, &latin_port, "portrait");
    print_layout(&multi, &multi_port, "portrait");
    print_layout(&mixed, &mixed_port, "portrait");

    let latin_fonts = pdffonts(&latin_port);
    assert_eq!(latin_fonts.len(), 1, "{latin_fonts:?}");
    assert!(
        latin_fonts[0].starts_with("Courier-Bold") && latin_fonts[0].contains("Type 1"),
        "{latin_fonts:?}"
    );
    assert_eq!(pdftotext(&latin_port), "Café office");
    let latin_ap = synthesized_ap_content(&latin_auto);
    assert!(
        latin_ap.contains("<436166E9206F6666696365> Tj"),
        "expected single-byte WinAnsi hex Tj with E9: {latin_ap}"
    );
    let ascii_stats = render_ppm_stats(&ascii_port);
    let latin_stats = render_ppm_stats(&latin_port);
    assert_eq!(
        (latin_stats.bbox.0, latin_stats.bbox.2),
        (ascii_stats.bbox.0, ascii_stats.bbox.2),
        "monospaced Courier-Bold horizontal ink bounds must match ASCII reference"
    );

    let multi_fonts = pdffonts(&multi_port);
    assert!(
        multi_fonts.iter().any(|line| line.contains("CID TrueType")),
        "multilingual must keep CID TrueType fallback: {multi_fonts:?}"
    );
    let mixed_fonts = pdffonts(&mixed_port);
    assert!(
        mixed_fonts.iter().any(|line| line.contains("CID TrueType")),
        "mixed string with one unencodable scalar must take full CID fallback: {mixed_fonts:?}"
    );

    // 2. Nonconstant-width WinAnsi font + CP1252 punctuation control
    let mut widths: Vec<Object> = (32..=233)
        .map(|code| {
            let w = match code {
                b'i' | b'l' | b' ' => 250,
                0x80 | 0x85 | 0x93 | 0x94 | 0x95 | 0x97 => 700,
                0xE9 => 550,
                _ => 500,
            };
            Object::Integer(w)
        })
        .collect();
    // Append an extra out-of-LastChar width entry to prove LastChar is enforced.
    widths.push(Object::Integer(500));
    let mut var_font = standard_type1("Helvetica", "WinAnsiEncoding");
    var_font.set("FirstChar", 32);
    var_font.set("LastChar", 233);
    var_font.set("Widths", widths);

    let cp1252 = dir.path("free-cp1252.pdf");
    let cp1252_text = "“Café” — €10… • ok";
    write_free_text_pdf(
        &cp1252,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/VarHelv 14 Tf 0 g"),
        utf16be_object(cp1252_text),
        Some("VarHelv"),
        Some(var_font.clone()),
        |_| {},
    );
    let cp1252_auto = dir.path("cp1252.auto.pdf");
    let cp1252_port = dir.path("cp1252.portrait.pdf");
    print_layout(&cp1252, &cp1252_auto, "auto");
    print_layout(&cp1252, &cp1252_port, "portrait");

    let cp1252_fonts = pdffonts(&cp1252_port);
    assert_eq!(cp1252_fonts.len(), 1, "{cp1252_fonts:?}");
    assert!(
        cp1252_fonts[0].starts_with("Helvetica") && cp1252_fonts[0].contains("Type 1"),
        "{cp1252_fonts:?}"
    );
    assert_eq!(pdftotext(&cp1252_port), cp1252_text);
    let cp1252_ap = synthesized_ap_content(&cp1252_auto);
    for expected_byte in ["93", "E9", "94", "97", "80", "85", "95"] {
        assert!(
            cp1252_ap.contains(expected_byte),
            "expected WinAnsi byte {expected_byte} in {cp1252_ap}"
        );
    }

    // Character code 0xEA ('ê' = 234 > LastChar 233) without MissingWidth must take CID fallback.
    let past_last = dir.path("free-past-lastchar.pdf");
    write_free_text_pdf(
        &past_last,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/VarHelv 14 Tf 0 g"),
        utf16be_object("Fête"),
        Some("VarHelv"),
        Some(var_font),
        |_| {},
    );
    let past_last_port = dir.path("past-lastchar.portrait.pdf");
    print_layout(&past_last, &past_last_port, "portrait");
    let past_last_fonts = pdffonts(&past_last_port);
    assert!(
        past_last_fonts
            .iter()
            .any(|line| line.contains("CID TrueType")),
        "code > LastChar without MissingWidth must fall back to CID: {past_last_fonts:?}"
    );
}

#[test]
fn l60_step1_quadding_alignment_and_bounded_tf_zero_autosize() {
    let dir = TempDir::new("l60");

    // 1. /Q = 0 (Left), 1 (Center), 2 (Right), 9 (invalid -> Left)
    let make_q = |name: &str, q: Option<i64>, text: &str| {
        let src = dir.path(&format!("{name}.pdf"));
        let port = dir.path(&format!("{name}.portrait.pdf"));
        write_free_text_pdf(
            &src,
            [20.0, 40.0, 220.0, 150.0],
            Some(b"/Courier-Bold 16 Tf 0 g"),
            Object::string_literal(text),
            Some("Courier-Bold"),
            Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
            |annot| {
                if let Some(q) = q {
                    annot.set("Q", q);
                }
            },
        );
        print_layout(&src, &port, "portrait");
        render_ppm_stats(&port).bbox
    };

    let left_bbox = make_q("free-left", Some(0), "Example Text");
    let invalid_bbox = make_q("free-invalid-q", Some(9), "Example Text");
    let center_bbox = make_q("free-center", Some(1), "Example Text");
    let right_bbox = make_q("free-right", Some(2), "Example Text");

    assert_eq!(left_bbox, invalid_bbox, "invalid /Q must default to Left");
    assert!(
        left_bbox.0 < center_bbox.0 && center_bbox.0 < right_bbox.0,
        "expected left ({left_bbox:?}) < center ({center_bbox:?}) < right ({right_bbox:?})"
    );
    assert_eq!(left_bbox.1, right_bbox.1);
    assert_eq!(left_bbox.3, right_bbox.3);
    // Center ink sits midway between Left and Right ink within 2 px rounding.
    let expected_center_x = (left_bbox.0 + right_bbox.0) / 2;
    assert!(
        center_bbox.0.abs_diff(expected_center_x) <= 2,
        "center x={} expected ~{}",
        center_bbox.0,
        expected_center_x
    );

    // 2. Multiline per-line right alignment on both simple and shaped text
    let multi_simple = dir.path("free-multiline-right-simple.pdf");
    write_free_text_pdf(
        &multi_simple,
        [20.0, 40.0, 220.0, 150.0],
        Some(b"/Courier-Bold 14 Tf 0 g"),
        Object::string_literal("Hi\nLonger line"),
        Some("Courier-Bold"),
        Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
        |annot| {
            annot.set("Q", 2);
        },
    );
    let multi_simple_auto = dir.path("free-multiline-right-simple.auto.pdf");
    print_layout(&multi_simple, &multi_simple_auto, "auto");
    let ap = synthesized_ap_content(&multi_simple_auto);
    let tm_xs: Vec<f64> = ap
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("1 0 0 1 ")?;
            rest.split_whitespace().next()?.parse::<f64>().ok()
        })
        .collect();
    assert_eq!(tm_xs.len(), 2, "{ap}");
    assert!(
        tm_xs[0] > tm_xs[1] + 50.0,
        "shorter first line must start further right than longer second line: {tm_xs:?}"
    );

    // 3. Tf 0 autosize on free-auto (160x45 Helvetica) and free-size-zero-tall (200x110 Courier-Bold)
    let free_auto = dir.path("free-auto.pdf");
    let free_auto_fixed12 = dir.path("free-auto-12.pdf");
    for (path, da) in [
        (&free_auto, b"/Helv 0 Tf 0 g".as_slice()),
        (&free_auto_fixed12, b"/Helv 12 Tf 0 g".as_slice()),
    ] {
        write_free_text_pdf(
            path,
            [40.0, 60.0, 200.0, 105.0],
            Some(da),
            Object::string_literal("Example Text"),
            Some("Helv"),
            Some(standard_type1("Helvetica", "WinAnsiEncoding")),
            |_| {},
        );
    }
    let free_auto_auto = dir.path("free-auto.auto.pdf");
    let free_auto_port = dir.path("free-auto.portrait.pdf");
    let free_auto_12_port = dir.path("free-auto-12.portrait.pdf");
    print_layout(&free_auto, &free_auto_auto, "auto");
    print_layout(&free_auto, &free_auto_port, "portrait");
    print_layout(&free_auto_fixed12, &free_auto_12_port, "portrait");

    let auto_ap = synthesized_ap_content(&free_auto_auto);
    let auto_tf: f64 = auto_ap
        .split_once(" Tf")
        .unwrap()
        .0
        .split_whitespace()
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        auto_tf > 18.0 && auto_tf <= 72.0,
        "free-auto Tf 0 should autosize well above 12pt, got {auto_tf}"
    );
    let auto_bbox = render_ppm_stats(&free_auto_port).bbox;
    let fixed12_bbox = render_ppm_stats(&free_auto_12_port).bbox;
    assert!(
        (auto_bbox.3 - auto_bbox.1) > (fixed12_bbox.3 - fixed12_bbox.1) + 20,
        "free-auto ink height ({auto_bbox:?}) must exceed 12pt ({fixed12_bbox:?})"
    );

    let free_tall = dir.path("free-size-zero-tall.pdf");
    let free_tall_12 = dir.path("free-size-zero-tall-12.pdf");
    for (path, da) in [
        (&free_tall, b"/Courier-Bold 0 Tf 0 g".as_slice()),
        (&free_tall_12, b"/Courier-Bold 12 Tf 0 g".as_slice()),
    ] {
        write_free_text_pdf(
            path,
            [20.0, 40.0, 220.0, 150.0],
            Some(da),
            Object::string_literal("Example Text"),
            Some("Courier-Bold"),
            Some(standard_type1("Courier-Bold", "WinAnsiEncoding")),
            |_| {},
        );
    }
    let free_tall_auto = dir.path("free-size-zero-tall.auto.pdf");
    let free_tall_port = dir.path("free-size-zero-tall.portrait.pdf");
    let free_tall_12_port = dir.path("free-size-zero-tall-12.portrait.pdf");
    print_layout(&free_tall, &free_tall_auto, "auto");
    print_layout(&free_tall, &free_tall_port, "portrait");
    print_layout(&free_tall_12, &free_tall_12_port, "portrait");

    let tall_ap = synthesized_ap_content(&free_tall_auto);
    let tall_tf: f64 = tall_ap
        .split_once(" Tf")
        .unwrap()
        .0
        .split_whitespace()
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        tall_tf > 30.0 && tall_tf <= 72.0,
        "free-size-zero-tall Tf 0 should autosize into tall box, got {tall_tf}"
    );
    let tall_bbox = render_ppm_stats(&free_tall_port).bbox;
    let tall_12_bbox = render_ppm_stats(&free_tall_12_port).bbox;
    assert!(
        (tall_bbox.3 - tall_bbox.1) > (tall_12_bbox.3 - tall_12_bbox.1) * 3,
        "free-size-zero-tall ink ({tall_bbox:?}) must fill tall box vs 12pt ({tall_12_bbox:?})"
    );

    // 4. Shaped text (no document font) with Tf 0 autosize + /Q 2 + /Rotate 90
    let shaped_auto = dir.path("free-shaped-auto-rotated.pdf");
    write_free_text_pdf(
        &shaped_auto,
        [40.0, 30.0, 150.0, 170.0],
        Some(b"/Missing 0 Tf 0 g"),
        utf16be_object("Café\nHi"),
        None,
        None,
        |annot| {
            annot.set("Q", 2);
            annot.set("Rotate", 90);
        },
    );
    let shaped_auto_out = dir.path("free-shaped-auto-rotated.auto.pdf");
    print_layout(&shaped_auto, &shaped_auto_out, "auto");
    let shaped_ap = synthesized_ap_content(&shaped_auto_out);
    let shaped_tf: f64 = shaped_ap
        .split_once(" Tf")
        .unwrap()
        .0
        .split_whitespace()
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        shaped_tf > 20.0 && shaped_tf <= 72.0,
        "shaped rotated Tf 0 should autosize, got {shaped_tf}"
    );

    // 5. Missing /DA and invalid negative Tf still fall back to 12 pt (not autosize)
    for (name, da) in [
        ("missing-da", None),
        ("negative-tf", Some(b"/Helv -5 Tf 0 g".as_slice())),
    ] {
        let src = dir.path(&format!("{name}.pdf"));
        let out = dir.path(&format!("{name}.auto.pdf"));
        write_free_text_pdf(
            &src,
            [20.0, 40.0, 220.0, 150.0],
            da,
            Object::string_literal("Hi"),
            Some("Helv"),
            Some(standard_type1("Helvetica", "WinAnsiEncoding")),
            |_| {},
        );
        print_layout(&src, &out, "auto");
        let ap = synthesized_ap_content(&out);
        let tf: f64 = ap
            .split_once(" Tf")
            .unwrap()
            .0
            .split_whitespace()
            .next_back()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(tf, 12.0, "{name} should fall back to 12pt, got {ap}");
    }
}
