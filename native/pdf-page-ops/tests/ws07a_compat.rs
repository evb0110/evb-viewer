#[path = "../../test-support/external_tool.rs"]
mod external_tool;

use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use std::fs::{remove_file, write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(1);

fn temp_path(prefix: &str, extension: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "evb-ws07a-{prefix}-{}-{id}.{extension}",
        std::process::id()
    ))
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(args)
        .output()
        .unwrap()
}

fn run_split(input: &Path, output: &Path, instructions_json: &str) -> Output {
    let instructions = temp_path("split-inst", "json");
    write(&instructions, instructions_json).unwrap();
    let result = run_cli(&[
        "split-pages",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--instructions-file",
        instructions.to_str().unwrap(),
    ]);
    let _ = remove_file(instructions);
    result
}

fn run_print_layout(input: &Path, output: &Path, view_mode: &str, orientation: &str) -> Output {
    run_cli(&[
        "print-layout",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--view-mode",
        view_mode,
        "--orientation",
        orientation,
    ])
}

fn pdftoppm_path() -> PathBuf {
    external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm")
}

struct PpmImage {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl PpmImage {
    fn pixel(&self, x: usize, y: usize) -> (u8, u8, u8) {
        let offset = (y * self.width + x) * 3;
        (
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
        )
    }
}

fn render_page_ppm(pdf: &Path, dpi: &str) -> PpmImage {
    let output = Command::new(pdftoppm_path())
        .args([
            "-r",
            dpi,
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
    assert_eq!(tokens[3], "255");
    let pixels = data[idx + 1..].to_vec();
    assert_eq!(pixels.len(), width * height * 3);
    PpmImage {
        width,
        height,
        pixels,
    }
}

fn build_single_page_pdf(
    media_box: [i64; 4],
    streams: &[&[u8]],
    annots: Vec<Object>,
) -> (Document, ObjectId, Vec<ObjectId>) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let stream_ids: Vec<ObjectId> = streams
        .iter()
        .map(|bytes| doc.add_object(Stream::new(dictionary! {}, bytes.to_vec())))
        .collect();
    let contents = if stream_ids.len() == 1 {
        Object::Reference(stream_ids[0])
    } else {
        Object::Array(stream_ids.iter().copied().map(Object::Reference).collect())
    };
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => media_box.map(Object::Integer).to_vec(),
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => contents,
    };
    if !annots.is_empty() {
        page.set("Annots", Object::Array(annots));
    }
    let page_id = doc.add_object(page);
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let root_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", root_id);
    (doc, page_id, stream_ids)
}

const WRAP_LEFT_HALF_JSON: &str = r#"{
  "pages": [
    {
      "sourcePageIndex": 0,
      "rotationQuarterTurns": 0,
      "outputs": [
        {
          "cropRect": { "x": 0, "y": 0, "width": 200, "height": 100 },
          "sourceClipRect": { "x": 0, "y": 0, "width": 100, "height": 100 }
        }
      ]
    }
  ]
}"#;

#[test]
fn split_clip_isolates_extra_q_missing_q_and_preserves_balanced_stream_object_ids() {
    let cases: [(&str, &[u8], usize, usize); 3] = [
        (
            "content-balanced",
            b"q\n1 0 0 rg 0 0 200 100 re f\nQ\n",
            0,
            1,
        ),
        ("content-extra-Q", b"Q\n1 0 0 rg 0 0 200 100 re f\n", 1, 1),
        ("content-missing-Q", b"q\n1 0 0 rg 0 0 200 100 re f\n", 0, 2),
    ];

    for (name, stream_bytes, expected_extra_q, expected_suffix_q) in cases {
        let (mut doc, _, source_stream_ids) =
            build_single_page_pdf([0, 0, 200, 100], &[stream_bytes], vec![]);
        let input = temp_path(name, "pdf");
        let output = temp_path(&format!("{name}-split"), "pdf");
        doc.save(&input).unwrap();

        let res = run_split(&input, &output, WRAP_LEFT_HALF_JSON);
        assert!(
            res.status.success(),
            "{name} split failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );

        let reopened = Document::load(&output).unwrap();
        let page_id = *reopened.get_pages().get(&1).unwrap();
        let contents = reopened
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(contents.len(), 3, "{name} should wrap source stream");
        // Untouched source stream stays shared by exact object ID and byte content.
        assert_eq!(
            contents[1].as_reference().unwrap(),
            source_stream_ids[0],
            "{name} must preserve source stream object ID"
        );
        assert_eq!(
            reopened
                .get_object(source_stream_ids[0])
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            stream_bytes
        );

        let prefix = reopened
            .get_object(contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let prefix_text = String::from_utf8(prefix.content.clone()).unwrap();
        assert_eq!(
            prefix_text.matches("\nq\n").count(),
            expected_extra_q,
            "{name} prefix: {prefix_text:?}"
        );
        let suffix = reopened
            .get_object(contents[2].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let suffix_text = String::from_utf8(suffix.content.clone()).unwrap();
        assert_eq!(
            suffix_text.matches("Q\n").count(),
            expected_suffix_q,
            "{name} suffix: {suffix_text:?}"
        );

        // pdftoppm pixel verification: left half is red, right half is white (clip holds!).
        let img = render_page_ppm(&output, "72");
        assert_eq!((img.width, img.height), (200, 100));
        let y = 50;
        assert_eq!(img.pixel(20, y), (255, 0, 0), "{name} 10% should be red");
        assert_eq!(img.pixel(90, y), (255, 0, 0), "{name} 45% should be red");
        assert_eq!(
            img.pixel(150, y),
            (255, 255, 255),
            "{name} 75% should be white"
        );
        assert_eq!(
            img.pixel(190, y),
            (255, 255, 255),
            "{name} 95% should be white"
        );

        let _ = remove_file(input);
        let _ = remove_file(output);
    }
}

fn stored_zlib(payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len()).unwrap();
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in payload {
        s1 = (s1 + u32::from(byte)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    let adler = (s2 << 16) | s1;
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

#[test]
fn split_clip_handles_cross_stream_tokens_and_literal_q_in_strings_comments_and_inline_images() {
    // Stream 1: comment with Q, literal string with escaped Q, unfiltered inline image with literal Q & fake EI,
    // ASCII85 inline image with literal Q/q, Flate inline image with embedded EI & Q,
    // then a literal string containing Q split across the two content streams.
    let mut part1 = Vec::new();
    part1.extend_from_slice(b"% Q q Q\n");
    part1.extend_from_slice(b"BT /F1 10 Tf 5 5 Td (literal Q \\) q) Tj ET\n");
    part1.extend_from_slice(b"q 10 0 0 10 0 0 cm BI /W 8 /H 1 /BPC 8 /CS /G ID  Q EI Q! EI Q\n");
    part1.extend_from_slice(
        b"q 10 0 0 10 0 0 cm BI /W 3 /H 1 /BPC 8 /CS /G /F /A85 ID QqQq~> EI Q\n",
    );
    part1.extend_from_slice(b"q 10 0 0 10 0 0 cm BI /W 8 /H 1 /BPC 8 /CS /G /F /Fl ID ");
    part1.extend_from_slice(&stored_zlib(b"\x01Q EI Qz"));
    part1.extend_from_slice(b" EI Q\n");
    part1.extend_from_slice(b"BT /F1 10 Tf 10 20 Td (CROSS Q ");
    // Stream 2 closes the cross-stream literal string, then emits one real unmatched Q before painting red.
    let part2 = b"BOUNDARY) Tj ET\nQ\n1 0 0 rg 0 0 200 100 re f\n";

    let (mut doc, _, source_stream_ids) =
        build_single_page_pdf([0, 0, 200, 100], &[&part1, part2], vec![]);
    let input = temp_path("split-token-inline", "pdf");
    let output = temp_path("split-token-inline-out", "pdf");
    doc.save(&input).unwrap();

    let res = run_split(&input, &output, WRAP_LEFT_HALF_JSON);
    assert!(
        res.status.success(),
        "split failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let reopened = Document::load(&output).unwrap();
    let page_id = *reopened.get_pages().get(&1).unwrap();
    let contents = reopened
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Contents")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(contents.len(), 4);
    assert_eq!(contents[1].as_reference().unwrap(), source_stream_ids[0]);
    assert_eq!(contents[2].as_reference().unwrap(), source_stream_ids[1]);

    // Exactly 1 extra `q` after clip (none of the literal Q bytes in comments/strings/images counted!).
    let prefix = reopened
        .get_object(contents[0].as_reference().unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&prefix.content)
            .matches("\nq\n")
            .count(),
        1
    );

    let img = render_page_ppm(&output, "72");
    assert_eq!(img.pixel(20, 50), (255, 0, 0));
    assert_eq!(img.pixel(90, 50), (255, 0, 0));
    assert_eq!(img.pixel(150, 50), (255, 255, 255));
    assert_eq!(img.pixel(190, 50), (255, 255, 255));

    let _ = remove_file(input);
    let _ = remove_file(output);
}

#[test]
fn split_clip_refuses_malformed_ambiguous_and_unsupported_inline_image_streams() {
    let cases: [(&str, Vec<&[u8]>); 3] = [
        ("malformed-string", vec![b"1 0 0 rg (unterminated"]),
        (
            "ambiguous-boundary-q",
            vec![b"1 0 0 rg", b"Q 0 0 200 100 re f"],
        ),
        (
            "unsupported-lzw-inline",
            vec![b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /LZW ID \x80 EI Q"],
        ),
    ];

    for (name, streams) in cases {
        let (mut doc, _, _) = build_single_page_pdf([0, 0, 200, 100], &streams, vec![]);
        let input = temp_path(name, "pdf");
        let output = temp_path(&format!("{name}-out"), "pdf");
        doc.save(&input).unwrap();

        let res = run_split(&input, &output, WRAP_LEFT_HALF_JSON);
        assert!(
            !res.status.success(),
            "{name} should be refused cleanly instead of emitting an unisolated clip"
        );
        assert!(
            !output.exists(),
            "{name} must not publish output on refusal"
        );

        let _ = remove_file(input);
        let _ = remove_file(output);
    }
}

#[test]
fn composed_print_isolates_unclosed_q_and_unmatched_q_before_flattening_annotations() {
    let build_print_fixture = |page_streams: &[&[u8]]| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let ap_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 60.into(), 60.into()],
            },
            b"1 0 0 rg 0 0 60 60 re f".to_vec(),
        ));
        let annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "F" => 4,
            "Rect" => vec![120.into(), 120.into(), 180.into(), 180.into()],
            "AP" => dictionary! { "N" => ap_id },
        });
        let stream_ids: Vec<ObjectId> = page_streams
            .iter()
            .map(|bytes| doc.add_object(Stream::new(dictionary! {}, bytes.to_vec())))
            .collect();
        let contents = if stream_ids.len() == 1 {
            Object::Reference(stream_ids[0])
        } else {
            Object::Array(stream_ids.iter().copied().map(Object::Reference).collect())
        };
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => contents,
            "Annots" => vec![Object::Reference(annot_id)],
        });
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }
            .into(),
        );
        let root_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", root_id);
        doc
    };

    // Control: properly closed q (0.25x scale + tiny clip in lower-left, blue fill).
    let control_stream =
        b"q\n0.25 0 0 0.25 10 10 cm\n0 0 40 40 re W n\n0 0 1 rg 0 0 40 40 re f\nQ\n";
    // Unclosed q with trailing comment (no newline!) — previously leaked CTM & clip into annotation.
    let unclosed_stream =
        b"q\n0.25 0 0 0.25 10 10 cm\n0 0 40 40 re W n\n0 0 1 rg 0 0 40 40 re f % trailing comment";
    // Both unmatched Q and unclosed q + token split across two streams.
    let extra_q_and_split_1 = b"Q\nq\n0.25 0 0 0.25 10 10 cm\n0 0 40 40 re W n\n0 0 1 r";
    let extra_q_and_split_2 = b"g 0 0 40 40 re f";

    let mut control_doc = build_print_fixture(&[control_stream]);
    let mut unclosed_doc = build_print_fixture(&[unclosed_stream]);
    let mut combo_doc = build_print_fixture(&[extra_q_and_split_1, extra_q_and_split_2]);

    let control_in = temp_path("print-control-in", "pdf");
    let control_out = temp_path("print-control-out", "pdf");
    let unclosed_in = temp_path("print-unclosed-in", "pdf");
    let unclosed_out = temp_path("print-unclosed-out", "pdf");
    let combo_in = temp_path("print-combo-in", "pdf");
    let combo_out = temp_path("print-combo-out", "pdf");

    control_doc.save(&control_in).unwrap();
    unclosed_doc.save(&unclosed_in).unwrap();
    combo_doc.save(&combo_in).unwrap();

    for (label, inp, out) in [
        ("control", &control_in, &control_out),
        ("unclosed", &unclosed_in, &unclosed_out),
        ("combo", &combo_in, &combo_out),
    ] {
        let res = run_print_layout(inp, out, "single", "portrait");
        assert!(
            res.status.success(),
            "print-layout ({label}) failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
    }

    let control_ppm = render_page_ppm(&control_out, "72");
    let unclosed_ppm = render_page_ppm(&unclosed_out, "72");
    let combo_ppm = render_page_ppm(&combo_out, "72");

    assert_eq!(
        unclosed_ppm.pixels, control_ppm.pixels,
        "unclosed q composed print must match closed-q control pixel-for-pixel"
    );
    assert_eq!(
        combo_ppm.pixels, control_ppm.pixels,
        "unmatched Q + unclosed q + split token composed print must match control pixel-for-pixel"
    );

    // Verify exact projected coordinates of the red annotation [120, 120, 180, 180]
    // on the 595.28 x 841.89 A4 portrait sheet:
    // scale = 595.28 / 200 = 2.9764; y_offset = (841.89 - 595.28) / 2 = 123.305
    // Center of annotation in PDF coords: (150, 150) -> sheet (446.46, 123.305 + 446.46 = 569.765)
    // In top-down 72-dpi raster coords: x ≈ 446, y ≈ 842 - 570 = 272.
    assert_eq!(
        unclosed_ppm.pixel(446, 272),
        (255, 0, 0),
        "annotation center must render red at its exact unshifted coordinates"
    );
    // And verify the blue page fill (PDF box [10, 10, 20, 20]) is still blue at its sheet spot:
    // center (15, 15) -> sheet (44.65, 123.305 + 44.65 = 167.95) -> raster (45, 842 - 168 = 674).
    assert_eq!(
        unclosed_ppm.pixel(45, 674),
        (0, 0, 255),
        "page content inside the unclosed q must still render blue"
    );
    // Outside both annotation and blue fill must stay white.
    assert_eq!(unclosed_ppm.pixel(100, 272), (255, 255, 255));

    for path in [
        control_in,
        control_out,
        unclosed_in,
        unclosed_out,
        combo_in,
        combo_out,
    ] {
        let _ = remove_file(path);
    }
}
