//! `evb-engine view` against the job protocol and the M04 controls of
//! docs/gpui-migration.md: identical tiles, the live-edit control of section
//! 2.5, the prepared-page key boundary and interned appearance documents.
#![cfg(not(any(target_family = "wasm", target_os = "android")))]

use evb_engine::{run, view::serve, Control};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

struct Reply {
    header: Value,
    payload: Vec<u8>,
}

/// Runs one view session over request lines and splits its framed replies.
fn view(lines: &[String]) -> Vec<Reply> {
    let input = lines.iter().fold(String::new(), |mut input, line| {
        input.push_str(line);
        input.push('\n');
        input
    });
    let mut output = Vec::new();
    serve(input.as_bytes(), &mut output).unwrap();
    let mut rest = output.as_slice();
    let mut replies = Vec::new();
    while !rest.is_empty() {
        let end = rest.iter().position(|&byte| byte == b'\n').unwrap();
        let header: Value = serde_json::from_slice(&rest[..end]).unwrap();
        let bytes = header["bytes"].as_u64().unwrap() as usize;
        replies.push(Reply {
            payload: rest[end + 1..end + 1 + bytes].to_vec(),
            header,
        });
        rest = &rest[end + 1 + bytes..];
    }
    replies
}

fn open(path: &Path, revision: &str) -> String {
    json!({"open": {"path": path, "revision": revision, "totalMb": 16384}}).to_string()
}

/// A render request with the slice spliced in verbatim, as the key sees it.
fn render(generation: u64, page: u32, size: (u32, u32), scale: f64, slice: &str) -> String {
    let (width, height) = size;
    format!(
        r#"{{"render":{{"generation":{generation},"page":{page},"matrix":[{scale},0,0,{},0,{height}],"width":{width},"height":{height},"opaque":true,"slice":{slice}}}}}"#,
        -scale
    )
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("evb-view-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_job(scratch: &Path, inputs: &[&Path], options: Value) -> (Value, Option<Vec<u8>>) {
    let request = json!({
        "inputs": inputs, "scratch": scratch,
        "job": {"kind": "pdf-operation", "options": options},
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let output = event["result"]["output"]
        .as_str()
        .map(|name| fs::read(scratch.join(name)).unwrap());
    (event["result"]["report"].clone(), output)
}

/// The section 2.5 fixture: a 128 pt page whose FreeText annotation 5 0 R
/// paints a solid 64×64 blue square.
fn freetext_pdf() -> Vec<u8> {
    let form = "0 0 1 rg 0 0 64 64 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 128 128] /Resources << >> /Contents 4 0 R /Annots [5 0 R] >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /Type /Annot /Subtype /FreeText /Rect [10 10 74 74] /F 4 /DA (/Helv 12 Tf 0 g) /AP << /N 6 0 R >> >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 64 64] /Resources << >> /Length {} >>\nstream\n{form}\nendstream",
            form.len()
        ),
    ];
    test_pdf(&objects)
}

fn test_pdf(objects: &[impl AsRef<[u8]>]) -> Vec<u8> {
    use std::io::Write as _;
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj", index + 1).unwrap();
        pdf.extend_from_slice(body.as_ref());
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    write!(pdf, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).unwrap();
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    pdf
}

fn blue_pixels(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|pixel| *pixel == [0, 0, 255, 255])
        .count()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").unwrap();
        text
    })
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let bits = chunk.iter().enumerate().fold(0u32, |bits, (index, &byte)| {
            bits | u32::from(byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            text.push(if index <= chunk.len() {
                ALPHABET[(bits >> (18 - 6 * index)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    text
}

/// A display slice of exactly `len` bytes, padded with hidden annotation ids.
fn padded_slice(len: usize) -> String {
    let mut ids: Vec<String> = Vec::new();
    let mut total = r#"{"intent":"display","hiddenAnnotationIds":[]}"#.len();
    loop {
        let separator = usize::from(!ids.is_empty());
        let remaining = len - total;
        if remaining <= separator + 2 + 128 {
            ids.push("x".repeat(remaining - separator - 2));
            break;
        }
        ids.push(format!("{:0>100}", ids.len()));
        total += separator + 102;
    }
    let slice = json!({"intent": "display", "hiddenAnnotationIds": ids}).to_string();
    assert_eq!(slice.len(), len);
    slice
}

#[test]
fn view_tiles_are_identical_to_run_tiles() {
    let scratch = Scratch::new("identical");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Section 2.4: fixed rectangles at three scales.
    // File, page count and (width, height, scale) per row.
    type Case = (&'static str, u32, [(u32, u32, f64); 3]);
    let cases: [Case; 3] = [
        (
            "landing/recorder/documents/noldeke-1880-raw-scan.pdf",
            4,
            [(340, 500, 0.5), (680, 1000, 1.0), (1360, 2000, 2.0)],
        ),
        (
            "tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf",
            2,
            [(298, 421, 0.5), (595, 842, 1.0), (1190, 1684, 2.0)],
        ),
        (
            "tests/fixtures/optimize-typeset-photo.pdf",
            1,
            [(306, 396, 0.5), (612, 792, 1.0), (1224, 1584, 2.0)],
        ),
    ];
    let slice = r#"{"intent":"display"}"#;
    for (file, pages, sizes) in cases {
        let path = root.join(file);
        let mut lines = vec![open(&path, "view")];
        let mut expected = Vec::new();
        for page in 1..=pages {
            for (width, height, scale) in sizes {
                let (_, pixels) = run_job(
                    &scratch.0,
                    &[&path],
                    json!({
                        "operation": "renderPageTile", "pages": [page],
                        "payload": {
                            "width": width, "height": height, "opaque": true,
                            "matrix": [scale, 0, 0, -scale, 0, height],
                            "slice": {"intent": "display"}, "revision": "test"
                        }
                    }),
                );
                expected.push(pixels.unwrap());
                lines.push(render(
                    lines.len() as u64,
                    page,
                    (width, height),
                    scale,
                    slice,
                ));
            }
        }
        let replies = view(&lines);
        assert_eq!(replies[0].header, json!({"type": "opened", "bytes": 0}));
        for (reply, pixels) in replies[1..].iter().zip(&expected) {
            assert_eq!(reply.header["type"], "tile", "{}", reply.header);
            assert!(reply.payload == *pixels, "{file}: {}", reply.header);
        }
        assert_eq!(replies.len(), expected.len() + 1);
    }
}

#[test]
fn saved_24mp_png_reopens_with_its_opacity_on_both_desktop_tile_paths() {
    use std::io::Write as _;

    let scratch = Scratch::new("placed-photo");
    let original = scratch.0.join("before.pdf");
    let saved = scratch.0.join("saved.pdf");
    fs::write(&original, freetext_pdf()).unwrap();

    // Its 72,000,000 RGB bytes alone exceed the ordinary stream limit.
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 6000, 4000);
        enc.set_color(png::ColorType::Rgba);
        enc.set_compression(png::Compression::Fast);
        enc.set_filter(png::Filter::NoFilter);
        let mut writer = enc.write_header().unwrap();
        let mut stream = writer.stream_writer().unwrap();
        let row = [255, 0, 0, 128].repeat(6000);
        for _ in 0..4000 {
            stream.write_all(&row).unwrap();
        }
        stream.finish().unwrap();
        writer.finish().unwrap();
    }
    let (_, output) = run_job(
        &scratch.0,
        &[&original],
        json!({
            "operation": "saveMutations",
            "payload": {
                "modifiedAt": "D:20260101000000Z",
                "placedImages": [{
                    "pageIndex": 0, "stableKey": "photo", "rotationDegrees": 0,
                    "x": 0.125, "y": 0.25, "width": 0.75, "height": 0.5,
                    "mimeType": "image/png", "byteLength": png.len(),
                    "bytesBase64": base64(&png), "sha256": hex(&Sha256::digest(&png))
                }]
            }
        }),
    );
    fs::write(&saved, output.unwrap()).unwrap();
    let slice = r#"{"intent":"display"}"#;
    let replies = view(&[
        open(&saved, "saved"),
        render(1, 1, (128, 128), 1.0, slice),
        render(2, 1, (128, 128), 1.0, slice),
    ]);
    assert_eq!(replies[1].header["type"], "tile", "{}", replies[1].header);
    let pixels = &replies[1].payload;
    assert_eq!(replies[2].header["reused"], true);
    assert_eq!(&replies[2].payload, pixels);
    let pixel = |x: usize, y: usize| {
        let i = (y * 128 + x) * 4;
        &pixels[i..i + 4]
    };
    assert_eq!(pixel(12, 72), [0, 0, 255, 255]); // Outside the photo.
    assert_eq!(pixel(40, 72), [128, 0, 127, 255]); // Over blue.
    assert_eq!(pixel(90, 72), [255, 127, 127, 255]); // Over paper.

    let (_, job) = run_job(
        &scratch.0,
        &[&saved],
        json!({
            "operation": "renderPageTile", "pages": [1],
            "payload": {
                "width": 128, "height": 128, "opaque": true,
                "matrix": [1, 0, 0, -1, 0, 128], "slice": {"intent": "display"}
            }
        }),
    );
    assert_eq!(job.as_ref(), Some(pixels));

    // A view that moves the photo paints it itself, from the photo's own pixels.
    let file = fs::read(&saved).unwrap();
    let find = |from: usize, what: &[u8]| {
        let found = file[from..].windows(what.len()).position(|at| at == what);
        from + found.unwrap()
    };
    let photo = {
        let mut from = 0;
        loop {
            let width = find(from, b"/Width 6000");
            let start = file[..width]
                .windows(4)
                .rposition(|at| at == b" obj")
                .unwrap();
            let end = find(width, b"stream");
            if file[start..end].windows(6).any(|at| at == b"/SMask") {
                let line = file[..start].rsplit(|byte| *byte == b'\n').next().unwrap();
                let id = std::str::from_utf8(line).unwrap();
                break id.split_once(' ').unwrap().0.parse::<u32>().unwrap();
            }
            from = end;
        }
    };
    let object = json!({"num": photo, "gen": 0});
    let stamp = json!({"intent": "none", "stamp": object});
    let replies = view(&[
        open(&saved, "saved"),
        json!({"read": {"generation": 1, "operation": "readViewerData",
            "payload": {"kind": "stampSize", "pageNumber": 1, "ref": object}}})
        .to_string(),
        json!({"render": {"generation": 2, "page": 1, "matrix": [0.1, 0, 0, -0.1, 0, 400],
            "width": 600, "height": 400, "opaque": false, "slice": stamp}})
        .to_string(),
    ]);
    let size = &replies[1].header["data"];
    assert_eq!(
        *size,
        json!({"kind": "stampSize", "width": 6000, "height": 4000})
    );
    assert_eq!(replies[2].header["type"], "tile", "{}", replies[2].header);
    let middle = 4 * (200 * 600 + 300);
    assert_eq!(replies[2].payload[middle..middle + 4], [255, 0, 0, 128]);
}

#[test]
fn live_edits_change_the_tile_without_touching_the_file() {
    let scratch = Scratch::new("live-edit");
    let pdf = scratch.0.join("freetext.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let plain = r#"{"intent":"display"}"#;
    let deleted = r#"{"intent":"display","edits":{"documents":[],"entries":[{"action":"delete","id":"5R"}]}}"#;
    let replies = view(&[
        open(&pdf, "fixed"),
        render(1, 1, (128, 128), 1.0, plain),
        render(2, 1, (128, 128), 1.0, deleted),
        render(3, 1, (128, 128), 1.0, plain),
    ]);
    let blue: Vec<_> = replies[1..]
        .iter()
        .map(|reply| blue_pixels(&reply.payload))
        .collect();
    assert_eq!(blue, [4096, 0, 4096]);
    assert_eq!(fs::read(&pdf).unwrap(), freetext_pdf());
}

#[test]
fn the_prepared_page_key_boundary_and_interned_appearances() {
    let scratch = Scratch::new("key");
    let pdf = scratch.0.join("freetext.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let revision = "r";
    let fixed = revision.len() + pdf.to_str().unwrap().len();
    let reused = |slice: &str| {
        let replies = view(&[
            open(&pdf, revision),
            render(1, 1, (32, 32), 0.25, slice),
            render(2, 1, (32, 32), 0.25, slice),
        ]);
        assert_eq!(replies[1].header["reused"], false);
        replies[2].header["reused"].as_bool().unwrap()
    };
    // Keys of 65,535 and 65,536 bytes reuse the prepared page, 65,537 does not.
    assert!(reused(&padded_slice(65_535 - fixed)));
    assert!(reused(&padded_slice(65_536 - fixed)));
    assert!(!reused(&padded_slice(65_537 - fixed)));

    // A large live edit: an appended FreeText appearance over 64 KiB encoded.
    let text: String = (0x410..=0x44f)
        .chain(0x3b1..=0x3c9)
        .chain(0x100..=0x17f)
        .chain(0x5d0..=0x5ea)
        .filter_map(char::from_u32)
        .collect();
    let boxes: Vec<_> = (0..8)
        .map(|index| {
            json!({"textBox": {
                "pageIndex": 0, "stableKey": format!("box-{index}"), "text": text,
                "rect": [8, 8, 120, 120], "rotation": 0, "fontSize": 6, "color": [200, 0, 0]
            }})
        })
        .collect();
    let (_, appearance) = run_job(
        &scratch.0,
        &[],
        json!({"operation": "textBoxAppearance", "payload": {
            "page": {"view": [0, 0, 128, 128], "rotation": 0, "userUnit": 1},
            "textBoxes": boxes,
        }}),
    );
    let document = base64(&appearance.unwrap());
    assert!(document.len() > 65_536, "{}", document.len());
    let digest = hex(&Sha256::digest(document.as_bytes()));
    let edit = |document: &str| {
        json!({"intent": "display", "edits": {
            "documents": [document],
            "entries": [{"action": "append", "id": "large", "appearanceDocument": 0, "appearanceIndex": 0}]
        }})
        .to_string()
    };
    let inline = edit(&document);
    let interned = edit(&format!("sha256:{digest}"));
    let plain = r#"{"intent":"display"}"#;
    let replies = view(&[
        open(&pdf, revision),
        render(1, 1, (128, 128), 1.0, plain),
        render(2, 1, (128, 128), 1.0, &inline),
        render(3, 1, (128, 128), 1.0, &inline),
        json!({"intern": {"digest": digest, "document": document}}).to_string(),
        render(4, 1, (128, 128), 1.0, &interned),
        render(5, 1, (128, 128), 1.0, &interned),
        r#""release""#.to_string(),
        render(6, 1, (128, 128), 1.0, &interned),
        render(7, 1, (128, 128), 1.0, plain),
    ]);
    let header = |index: usize| &replies[index].header;
    assert_ne!(replies[1].payload, replies[2].payload, "the edit paints");
    assert_eq!(
        header(3)["reused"],
        false,
        "an inline large edit is over the cap"
    );
    assert_eq!(
        header(4),
        &json!({"type": "interned", "digest": digest, "bytes": 0})
    );
    assert_eq!(header(5)["reused"], false);
    assert_eq!(
        header(6)["reused"],
        true,
        "an interned edit stays under the cap"
    );
    assert_eq!(replies[5].payload, replies[2].payload);
    assert_eq!(replies[6].payload, replies[2].payload);
    assert_eq!(header(7), &json!({"type": "released", "bytes": 0}));
    assert_eq!(
        header(8)["type"],
        "error",
        "release evicts interned documents"
    );
    assert_eq!(header(8)["generation"], 6);
    assert_eq!(
        header(9)["reused"],
        false,
        "release drops the prepared page"
    );
    assert_eq!(replies[9].payload, replies[1].payload);
}

/// Output sink that counts flushed replies and arms idle-eviction observation
/// only once the writer has flushed the final expected reply.
struct ArmAfterFlushes<'a> {
    flushes: usize,
    expected: usize,
    armed: &'a AtomicBool,
}

impl std::io::Write for ArmAfterFlushes<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes += 1;
        if self.flushes == self.expected {
            self.armed.store(true, Ordering::Release);
        }
        Ok(())
    }
}

/// Session input that stays genuinely open and silent after all initial
/// requests until `serve`'s idle timeout fires its post-flush release hook,
/// then verifies the cached bytes before closing with EOF.
struct SilentUntilIdleInput<'a> {
    bytes: &'a [u8],
    picture_bytes: usize,
    idle_bytes_rx: std::sync::mpsc::Receiver<usize>,
}

impl std::io::Read for SilentUntilIdleInput<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.bytes.is_empty() {
            return self.bytes.read(buffer);
        }
        let cached = self
            .idle_bytes_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("idle picture eviction did not fire within 30 s while input stayed silent");
        assert!(
            (1..self.picture_bytes).contains(&cached),
            "idle timeout left cached bytes at {cached} (expected 1..{})",
            self.picture_bytes
        );
        Ok(0)
    }
}

#[test]
fn an_oversized_picture_stays_decoded_for_a_run_of_tiles_only() {
    let scratch = Scratch::new("oversized");
    let pdf = scratch.0.join("scans.pdf");
    // The 36 MB picture alone is over the 32 MiB cache of this host.
    let picture = 6000 * 6000;
    fs::write(&pdf, scan_pdf(&[(6000, 6000), (6000, 6000)])).unwrap();
    let bytes = evb_pdf_page_ops::prepared_tile_page_bytes;
    let tile = |generation, page| render(generation, page, (64, 64), 0.5, PLAIN);
    let first = [open(&pdf, "r"), tile(1, 1), tile(2, 1)];
    let run = view(&first);
    assert_eq!(run[2].header["reused"], true);
    assert_eq!(run[1].payload, run[2].payload);
    assert!(bytes() > picture, "the next tile must not decode it again");

    // The next page's picture replaces it. A quiet moment frees both.
    view(&[open(&pdf, "r"), tile(1, 1), tile(2, 2)]);
    assert!((picture..2 * picture).contains(&bytes()));
    let input = first.join("\n") + "\n";
    let (idle_bytes_tx, idle_bytes_rx) = std::sync::mpsc::channel();
    let armed = AtomicBool::new(false);
    evb_engine::view::serve_with_idle_timeouts(
        std::io::BufReader::new(SilentUntilIdleInput {
            bytes: input.as_bytes(),
            picture_bytes: picture,
            idle_bytes_rx,
        }),
        ArmAfterFlushes {
            flushes: 0,
            expected: first.len(),
            armed: &armed,
        },
        std::time::Duration::from_millis(250),
        std::time::Duration::from_secs(5),
        || {
            if armed.load(Ordering::Acquire) {
                let _ = idle_bytes_tx.send(bytes());
            }
        },
        || {},
    )
    .unwrap();
    assert!(
        armed.load(Ordering::Acquire),
        "all three replies must flush before closing the session"
    );
    assert!((1..picture).contains(&bytes()), "the page itself stays");
}

/// The rows of a page that is read ahead. The first names the rest, so the engine
/// decodes their part of the picture with its own, and draws only itself.
#[test]
fn rows_decoded_for_the_tiles_to_come_look_the_same() {
    let scratch = Scratch::new("coming");
    let pdf = scratch.0.join("page.pdf");
    let (width, height, row) = (2480_u32, 3508_u32, 512_u32);
    let jp2 = include_bytes!("fixtures/codecs/page.jp2");
    let content = format!("q {width} 0 0 {height} 0 0 cm /Im Do Q");
    let mut picture = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode /Length {} >>\nstream\n",
        jp2.len()
    )
    .into_bytes();
    picture.extend_from_slice(jp2);
    picture.extend_from_slice(b"\nendstream");
    let objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>").into_bytes(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        picture,
    ];
    fs::write(&pdf, test_pdf(&objects)).unwrap();
    let rows = 4;
    let draw = |count: u32, coming: bool| {
        let mut lines = vec![open(&pdf, "r")];
        for index in 0..count {
            let top = height - index * row;
            let coming = if coming && index == 0 {
                format!(r#""coming":[0,0,{width},{}],"#, rows * row)
            } else {
                String::new()
            };
            lines.push(format!(
                r#"{{"render":{{"generation":{},"page":1,"matrix":[1,0,0,-1,0,{top}],"width":{width},"height":{row},"opaque":true,{coming}"slice":{PLAIN}}}}}"#,
                index + 1
            ));
        }
        let replies = view(&lines);
        let pixels: Vec<_> = replies[1..]
            .iter()
            .map(|reply| {
                assert_eq!(reply.header["type"], "tile", "{}", reply.header);
                hex(&Sha256::digest(&reply.payload))
            })
            .collect();
        (pixels, evb_pdf_page_ops::prepared_tile_page_bytes())
    };
    let (plain, all) = draw(rows, false);
    assert_eq!(draw(rows, true).0, plain);
    assert!(plain.windows(2).all(|pair| pair[0] != pair[1]));
    // The first row alone keeps the picture's rows of all of them, and no more.
    let (one, at_once) = (draw(1, false).1, draw(1, true).1);
    assert!(one + (width * row) as usize <= at_once, "{one} {at_once}");
    assert!(at_once <= all + (width * 64) as usize, "{at_once} {all}");
}

/// Pages that each show one gray picture of the given size.
fn scan_pdf(sizes: &[(usize, usize)]) -> Vec<u8> {
    use std::io::Write as _;
    let kids: String = (0..sizes.len())
        .map(|index| format!("{} 0 R ", 3 + index * 3))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", sizes.len()).into_bytes(),
    ];
    for (index, (width, height)) in sizes.iter().enumerate() {
        let first = 3 + index * 3;
        let content = "q 128 0 0 128 0 0 cm /Im Do Q";
        // PDF predictor rows are PNG rows, so a PNG's data stream serves as is.
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, *width as u32, *height as u32);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().unwrap();
        let mut stream = writer.stream_writer().unwrap();
        for y in 0..*height {
            let gray = (y / 40 * 50 + index * 20) as u8;
            stream.write_all(&vec![gray; *width]).unwrap();
        }
        stream.finish().unwrap();
        writer.finish().unwrap();
        let (mut rows, mut chunks) = (Vec::new(), &png[8..]);
        while chunks.len() >= 12 {
            let len = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
            if &chunks[4..8] == b"IDAT" {
                rows.extend_from_slice(&chunks[8..8 + len]);
            }
            chunks = &chunks[12 + len..];
        }
        let mut picture = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Columns {width} >> /Length {} >>\nstream\n",
            rows.len()
        )
        .into_bytes();
        picture.extend_from_slice(&rows);
        picture.extend_from_slice(b"\nendstream");
        objects.extend([
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 128 128] /Resources << /XObject << /Im {} 0 R >> >> /Contents {} 0 R >>",
                first + 2,
                first + 1
            )
            .into_bytes(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
            picture,
        ]);
    }
    test_pdf(&objects)
}

const PLAIN: &str = r#"{"intent":"display"}"#;

fn preview(generation: u64, page: u32) -> String {
    render(generation, page, (32, 32), 0.25, PLAIN)
        .replace(r#""opaque""#, r#""preview":true,"opaque""#)
}

/// Each reply's page number and whether the page had to be prepared for it.
fn prepared(lines: &[String]) -> Vec<bool> {
    view(lines)
        .iter()
        .filter(|reply| reply.header["type"] == "tile")
        .map(|reply| reply.header["reused"] == false)
        .collect()
}

#[test]
fn the_page_in_view_stays_prepared_through_previews_and_read_ahead() {
    let scratch = Scratch::new("pages");
    let pdf = scratch.0.join("scans.pdf");
    fs::write(&pdf, scan_pdf(&[(600, 600); 12])).unwrap();
    let tile = |generation, page, scale| render(generation, page, (64, 64), scale, PLAIN);

    // Read-ahead of the next pages, then previews across the document.
    let mut lines = vec![
        open(&pdf, "r"),
        tile(1, 1, 1.0),
        tile(2, 2, 1.0),
        tile(3, 3, 1.0),
    ];
    lines.extend((4..=12).map(|page| preview(u64::from(page), page)));
    lines.extend([
        tile(13, 1, 3.0),
        tile(14, 2, 3.0),
        preview(15, 3),
        tile(16, 4, 1.0),
    ]);
    let mut expected = vec![true; 12];
    expected.extend([false, false, false, true]);
    assert_eq!(prepared(&lines), expected);

    // A zoom of a kept page has the pixels a new session draws.
    let kept = view(&lines);
    for (generation, page) in [(13, 1), (14, 2)] {
        let fresh = view(&[open(&pdf, "r"), tile(generation, page, 3.0)]);
        assert_eq!(kept[generation as usize].payload, fresh[1].payload);
    }

    // A new open, another revision and a release leave no old page behind.
    let mut reopened = vec![
        open(&pdf, "r"),
        tile(1, 1, 1.0),
        open(&pdf, "r"),
        tile(2, 1, 1.0),
    ];
    reopened.extend([
        open(&pdf, "s"),
        tile(3, 1, 1.0),
        r#""release""#.to_owned(),
        tile(4, 1, 1.0),
    ]);
    assert_eq!(prepared(&reopened), [true; 4]);
}

/// A page over the 16 MiB of drawing instructions an ordinary page may have.
fn drawing_pdf() -> Vec<u8> {
    dense_pdf("0 200 m 10 210 l S\n")
}

/// A page with more instructions than the browser build accepts: `line` over
/// and over, then a red line and a blue box.
fn dense_pdf(line: &str) -> Vec<u8> {
    let stroke = line.repeat(8000);
    let marks = "1 0 0 RG 5 w 3 91 m 97 12 l S 0 0 1 rg 20 30 80 7.5 re f";
    let streams = "4 0 R ".repeat(16 * 1024 * 1024 / stroke.len() + 1);
    let stream = |text: &str| format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len());
    test_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 128 128] /Resources << >> /Contents [{streams} 5 0 R] >>"),
        stream(&stroke),
        stream(marks),
    ])
}

#[test]
fn a_large_drawing_is_prepared_once_and_its_view_drawn_at_once() {
    let scratch = Scratch::new("drawing");
    let pdf = scratch.0.join("plan.pdf");
    fs::write(&pdf, drawing_pdf()).unwrap();
    // The left and the right half of one 256 pixel view at twice the size.
    let half = |generation, x: i32, view: Option<Value>| {
        let mut tile = json!({
            "generation": generation, "page": 1, "matrix": [2, 0, 0, -2, -x, 256],
            "width": 128, "height": 256, "opaque": true, "slice": {"intent": "display"},
        });
        if let Some(view) = view {
            tile["view"] = view;
        }
        json!({ "render": tile }).to_string()
    };
    let lines = [
        open(&pdf, "r"),
        preview(1, 1),
        half(2, 0, Some(json!([0, 0, 256, 256]))),
        half(3, 128, None),
        half(4, 0, None),
    ];
    let replies = view(&lines);
    let reused: Vec<_> = replies[1..].iter().map(|r| &r.header["reused"]).collect();
    assert_eq!(reused, [false, true, true, true], "{}", replies[2].header);
    let alone = view(&[open(&pdf, "r"), half(1, 128, None)]);
    for (drawn, single) in [(2, &replies[4]), (3, &alone[1])] {
        assert_eq!(replies[drawn].payload.len(), 128 * 256 * 4);
        let pairs = replies[drawn].payload.iter().zip(&single.payload);
        assert!(pairs.into_iter().all(|(a, b)| a.abs_diff(*b) <= 1));
    }
    assert!(blue_pixels(&replies[2].payload) > 0);
}

#[test]
fn a_page_prepared_ahead_is_ready_for_its_first_tile_and_looks_the_same() {
    let scratch = Scratch::new("ahead");
    let prepare = |page: u32| {
        json!({"prepare": {"generation": 1, "page": page, "slice": {"intent": "display"}}})
            .to_string()
    };
    for (name, bytes) in [("plan", drawing_pdf()), ("note", freetext_pdf())] {
        let pdf = scratch.0.join(format!("{name}.pdf"));
        fs::write(&pdf, bytes).unwrap();
        let tile = render(2, 1, (128, 128), 1., PLAIN);
        let ahead = view(&[open(&pdf, "r"), prepare(1), tile.clone()]);
        assert_eq!(
            ahead[1].header,
            json!({"type": "data", "generation": 1, "data": null, "bytes": 0})
        );
        assert_eq!(ahead[2].header["reused"], true, "{name}");
        let alone = view(&[open(&pdf, "r"), tile.clone()]);
        assert_eq!(alone[1].header["reused"], false, "{name}");
        assert!(ahead[2].payload == alone[1].payload, "{name}");
        // A page that is not there spoils nothing for the one that is.
        let absent = view(&[open(&pdf, "r"), prepare(9), tile]);
        assert_eq!(absent[1].header["type"], "error");
        assert!(absent[2].payload == alone[1].payload, "{name}");
    }
}

#[test]
fn prepared_pages_share_one_byte_limit() {
    let scratch = Scratch::new("limit");
    let pdf = scratch.0.join("scans.pdf");
    // About 15 MB each with its PDF: two fit the 32 MiB of a host without a
    // stated allowance.
    fs::write(&pdf, scan_pdf(&[(3000, 3000); 3])).unwrap();
    let tile = |generation, page| render(generation, page, (64, 64), 0.5, PLAIN);
    let order = [1, 2, 1, 3, 1, 2];
    let mut lines = vec![open(&pdf, "r")];
    lines.extend(
        order
            .iter()
            .zip(1..)
            .map(|(&page, generation)| tile(generation, page)),
    );
    // Page 3 displaces page 2, the least recently used, and never page 1.
    assert_eq!(prepared(&lines), [true, true, false, true, false, true]);
}

#[test]
fn each_message_answers_once_and_malformed_requests_get_errors() {
    let scratch = Scratch::new("messages");
    let pdf = scratch.0.join("freetext.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let plain = r#"{"intent":"display"}"#;
    let replies = view(&[
        render(1, 1, (8, 8), 1.0, plain),
        json!({"open": {"path": scratch.0.join("missing.pdf"), "revision": "r"}}).to_string(),
        json!({"open": {"path": pdf, "revision": "r", "extra": 1}}).to_string(),
        open(&pdf, "r"),
        render(2, 0, (8, 8), 1.0, plain),
        json!({"read": {"generation": 3, "operation": "readViewerData", "payload": {"kind": "document"}}}).to_string(),
        json!({"read": {"generation": 4, "operation": "readViewerSlice", "page": 1, "payload": {"intent": "display"}}}).to_string(),
        json!({"read": {"generation": 5, "operation": "readViewerData", "page": 1, "payload": {"kind": "document"}}}).to_string(),
        json!({"intern": {"digest": "00", "document": "AAAA"}}).to_string(),
        r#""close""#.to_string(),
        open(&pdf, "after close"),
    ]);
    let codes: Vec<_> = replies
        .iter()
        .map(|reply| {
            let header = &reply.header;
            assert_eq!(header["bytes"], reply.payload.len());
            match header["type"].as_str().unwrap() {
                "error" => format!("error {} {}", header["code"], header["generation"]),
                kind => kind.to_string(),
            }
        })
        .collect();
    assert_eq!(
        codes,
        [
            r#"error "invalid-request" 1"#,
            r#"error "io" null"#,
            r#"error "invalid-request" null"#,
            "opened",
            r#"error "native-failure" 2"#,
            "data",
            "data",
            r#"error "native-failure" 5"#,
            r#"error "invalid-request" null"#,
            "closed",
        ]
    );
    assert_eq!(
        replies[5].header["data"]["pageCount"], 1,
        "{}",
        replies[5].header
    );
    assert!(replies[6].payload.starts_with(b"%PDF-"));

    // A file changed in place after `open` no longer has the session's revision.
    struct ChangeAfterOpen<'a> {
        lines: Vec<String>,
        file: &'a Path,
    }
    impl std::io::Read for ChangeAfterOpen<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.lines.is_empty() {
                return Ok(0);
            }
            if self.lines.len() == 1 {
                fs::write(self.file, b"%PDF-1.7\nchanged in place\n")?;
            }
            let line = format!("{}\n", self.lines.remove(0));
            buffer[..line.len()].copy_from_slice(line.as_bytes());
            Ok(line.len())
        }
    }
    let mut output = Vec::new();
    let lines = vec![open(&pdf, "r"), render(9, 1, (8, 8), 1.0, plain)];
    serve(
        std::io::BufReader::new(ChangeAfterOpen { lines, file: &pdf }),
        &mut output,
    )
    .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(
        output.ends_with(concat!(
            r#"{"type":"error","generation":9,"code":"stale-revision","#,
            r#""message":"The document changed on disk after it was opened","bytes":0}"#,
            "\n"
        )),
        "{output}"
    );
}

#[test]
fn a_panic_fails_its_own_request_and_the_session_serves_on() {
    let scratch = Scratch::new("panic");
    let pdf = scratch.0.join("freetext.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let plain = r#"{"intent":"display"}"#;
    let replies = view(&[
        open(&pdf, "r"),
        render(1, 1, (64, 64), 0.5, plain),
        // The byte count of this tile overflows, which stands for any panic in a decoder.
        render(2, 1, (u32::MAX, u32::MAX), 0.5, plain),
        render(3, 1, (64, 64), 0.5, plain),
        json!("close").to_string(),
    ]);
    assert_eq!(replies[2].header["type"], "error");
    assert_eq!(replies[2].header["generation"], 2);
    assert_eq!(replies[2].header["code"], "panic");
    assert_eq!(replies[3].header["type"], "tile");
    assert_eq!(replies[3].payload, replies[1].payload);
    assert_eq!(replies[4].header["type"], "closed");
}

#[test]
fn cancel_skips_queued_pdf_renders_without_restarting_the_session() {
    let scratch = Scratch::new("cancel-pdf");
    let pdf = scratch.0.join("freetext.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let plain = r#"{"intent":"display"}"#;
    let replies = view(&[
        open(&pdf, "r1"),
        render(1, 1, (64, 64), 0.5, plain),
        render(2, 1, (64, 64), 0.5, plain),
        json!({"cancel": {"generation": 2}}).to_string(),
        render(3, 1, (64, 64), 0.5, plain),
        json!("close").to_string(),
    ]);
    assert_eq!(replies[0].header["type"], "opened");
    // Generation 2 is guaranteed cancelled because cancel(2) is read ahead of it;
    // generation 1 may complete or cancel depending on scheduling, and generation 3
    // must render normally on the same open session.
    assert_eq!(replies[2].header["type"], "error", "{}", replies[2].header);
    assert_eq!(replies[2].header["generation"], 2);
    assert_eq!(replies[2].header["code"], "cancelled");
    assert_eq!(replies[3].header["type"], "tile", "{}", replies[3].header);
    assert_eq!(replies[3].header["generation"], 3);
    assert_eq!(replies[4].header["type"], "closed");
}

#[test]
fn dense_viewer_data_preserves_all_fonts_and_resumes_after_invisible_annotations() {
    let scratch = Scratch::new("dense");
    let path = scratch.0.join("page.pdf");
    let mut fonts = String::new();
    let mut marks = String::new();
    for i in 0..130 {
        write!(fonts, "/F{i} {} 0 R ", i + 5).unwrap();
        writeln!(marks, "BT /F{i} 10 Tf 10 {} Td (x) Tj ET", i * 5 + 10).unwrap();
    }
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << {fonts} >> >> /Contents 4 0 R /Annots [{} << /Subtype /Link /Rect [10 10 20 20] /A << /S /URI /URI (https://example.org/last) >> >>] >>", "null ".repeat(4096)),
        format!("<< /Length {} >>\nstream\n{marks}\nendstream", marks.len()),
    ];
    objects.extend((0..130).map(|_| {
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_string()
    }));
    fs::write(&path, test_pdf(&objects)).unwrap();
    let read = |generation: u64, payload: Value| {
        json!({"read":{"generation":generation,"operation":"readViewerData","payload":payload}})
            .to_string()
    };
    let replies = view(&[
        open(&path, "v1"),
        read(1, json!({"kind":"text","pageNumber":1,"options":{}})),
        read(
            2,
            json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":0}),
        ),
        read(
            3,
            json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":4096}),
        ),
        read(
            4,
            json!({"kind":"annotations","pageNumber":1,"intent":"display"}),
        ),
    ]);
    let text = &replies[1].header["data"];
    assert_eq!(text["kind"], "text");
    let items = text["content"]["items"].as_array().unwrap();
    assert_eq!(items.iter().filter(|i| i["str"] == "x").count(), 130);
    assert_eq!(
        replies[2].header["data"],
        json!({"kind":"annotations","annotations":[],"nextIndex":4096})
    );
    let last = &replies[3].header["data"];
    assert_eq!(last["annotations"][0]["url"], "https://example.org/last");
    assert_eq!(last, &replies[4].header["data"]);
}

/// Chrome wrote both pages. It gives an emoji and a variable font a Type 3 font
/// whose glyphs have y down, and that must not cost the page its text.
#[test]
fn a_page_chrome_wrote_with_an_emoji_or_a_variable_font_has_text() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chrome-type3-fonts.pdf");
    let expected = [
        ["Before the emoji.", "Smile 😀 here.", "After the emoji."],
        [
            "Before the phrase.",
            "One variable phrase inside a line.",
            "After the phrase.",
        ],
    ];
    let lines = |content: &Value| -> Vec<String> {
        let mut text = String::new();
        for item in content["items"].as_array().unwrap() {
            text.push_str(item["str"].as_str().unwrap_or_default());
            if item["hasEOL"] == true {
                text.push('\n');
            }
        }
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    };

    // What the viewer selects and copies.
    let read = |page: usize| {
        json!({"read": {"generation": page, "operation": "readViewerData", "payload": {
            "kind": "text", "pageNumber": page, "includeGlyphlessFonts": true,
            "options": {
                "includeMarkedContent": true, "disableNormalization": true,
                "textBox": "view", "omitUnmappedText": true, "includeCharMetrics": true,
            },
        }}})
        .to_string()
    };
    let replies = view(&[open(&path, "v1"), read(1), read(2)]);
    for (reply, expected) in replies[1..].iter().zip(&expected) {
        assert_eq!(lines(&reply.header["data"]["content"]), expected);
    }

    // What Find looks through.
    let scratch = Scratch::new("chrome-text");
    let request = json!({
        "inputs": [&path], "scratch": &scratch.0,
        "job": {"kind": "search", "options": {
            "op": "text", "purpose": "visible-search", "pages": [1, 2],
        }},
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let output = scratch.0.join(event["result"]["output"].as_str().unwrap());
    let pages = fs::read_to_string(output).unwrap();
    assert_eq!(pages.lines().count(), 2);
    for (page, expected) in pages.lines().zip(&expected) {
        let page: Value = serde_json::from_str(page).unwrap();
        assert_eq!(lines(&page[1]["content"]), expected);
    }
}

#[test]
fn desktop_direct_scan_keeps_its_good_rows_and_matches_both_tile_paths() {
    use std::io::Write as _;
    let scratch = Scratch::new("direct-scan");
    let path = scratch.0.join("scan.pdf");
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 4961, 7016);
        enc.set_color(png::ColorType::Rgb);
        enc.set_compression(png::Compression::Fast);
        enc.set_filter(png::Filter::NoFilter);
        let mut writer = enc.write_header().unwrap();
        let mut target = writer.stream_writer().unwrap();
        let row = [53, 102, 145].repeat(4961);
        for _ in 0..7016 {
            target.write_all(&row).unwrap();
        }
        target.finish().unwrap();
    }
    // PNG's IDAT chunks are one Flate stream with a predictor byte per row.
    let mut plane = Vec::new();
    let mut chunks = &png[8..];
    while !chunks.is_empty() {
        let n = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
        if &chunks[4..8] == b"IDAT" {
            plane.extend_from_slice(&chunks[8..8 + n]);
        }
        chunks = &chunks[n + 12..];
    }
    let save = |bytes: &[u8]| {
        let mut image = format!("<< /Type /XObject /Subtype /Image /Width 4961 /Height 7016 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 3 /Columns 4961 >> /Length {} >>\nstream\n",bytes.len()).into_bytes();
        image.extend_from_slice(bytes);
        image.extend_from_slice(b"\nendstream");
        let ops = "q 4961 0 0 7016 0 0 cm /Scan Do Q";
        fs::write(&path, test_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4961 7016] /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{ops}\nendstream",ops.len()).into_bytes(),
            image,
        ])).unwrap();
    };
    save(&plane);
    let lines = [
        json!({"open":{"path":path,"revision":"v1","memoryMb":1024}}).to_string(),
        render(1, 1, (32, 32), 1., r#"{"intent":"display"}"#),
        render(2, 1, (64, 32), 1., r#"{"intent":"display"}"#),
    ];
    let replies = view(&lines);
    assert_eq!(replies[1].header["type"], "tile", "{}", replies[1].header);
    assert_eq!(replies[1].payload, [53, 102, 145, 255].repeat(32 * 32));
    assert_eq!(replies[2].header["reused"], true);
    assert_eq!(replies[2].payload, [53, 102, 145, 255].repeat(64 * 32));
    let (_, pixels) = run_job(
        &scratch.0,
        &[&path],
        json!({
            "operation":"renderPageTile","pages":[1],"payload":{
            "width":32,"height":32,"opaque":true,"matrix":[1,0,0,-1,0,32],"slice":{"intent":"display"}
        }}),
    );
    assert_eq!(pixels.unwrap(), replies[1].payload);
    // A damaged end leaves the rows before it. Without any row there is nothing to show.
    let damaged = |bytes: &[u8], revision| {
        save(bytes);
        view(&[
            open(&path, revision),
            render(1, 1, (32, 32), 1., r#"{"intent":"display"}"#),
        ])
        .remove(1)
    };
    let whole = damaged(&plane[..plane.len() - 1], "v2");
    assert_eq!(whole.payload, replies[1].payload);
    // Only the checksum is cut, so every row is there.
    assert_eq!(whole.header["partial"], false);
    let cut = damaged(&plane[..plane.len() / 2], "v3");
    assert_eq!(cut.header["partial"], true, "{}", cut.header);
    // The window shows the last rows, which are lost.
    assert_eq!(cut.payload, [255; 32 * 32 * 4]);
    let rejected = damaged(&[0; 64], "v4");
    assert_eq!(rejected.header["code"], "damaged-image");
    assert!(rejected.payload.is_empty());
}

fn check_combine_limit(
    name: &str,
    width: u16,
    cases: &[(u32, u16, bool)],
    picture: impl Fn(u16) -> Vec<u8>,
    check_page: impl Fn(&Path),
) {
    let scratch = Scratch::new(name);
    let input = scratch.0.join(name);
    for &(memory, height, accepted) in cases {
        let request = json!({
            "inputs": [input], "scratch": scratch.0, "memoryMb": memory,
            "job": {"kind": "images-to-pdf", "options": {"names": [name], "imagePageWidthPoints": 64}}
        });
        let request = serde_json::to_vec(&request).unwrap();
        fs::write(&input, picture(height)).unwrap();
        let event = serde_json::to_value(run(&request, &Control::default(), &|_, _| {})).unwrap();
        if accepted {
            assert_eq!(event["type"], "result", "{event}");
            let output = scratch.0.join(event["result"]["output"].as_str().unwrap());
            check_page(&output);
            fs::remove_file(output).unwrap();
        } else {
            assert_eq!(event["code"], "too-large", "{event}");
            let message = event["message"].as_str().unwrap();
            assert!(
                message.contains(name) && message.contains(&format!("{width}x{height}")),
                "{event}"
            );
            assert!(fs::read_dir(&scratch.0).unwrap().all(|entry| !entry
                .unwrap()
                .path()
                .join("output")
                .exists()));
        }
    }
}

#[test]
fn combine_jpeg_at_stable_limit() {
    check_combine_limit(
        "photo.jpg",
        10000,
        &[
            (1024, 7999, true),
            (1024, 8001, false),
            (4096, 16000, true),
            (4096, 16900, false),
        ],
        |height| {
            let mut jpeg = Vec::new();
            jpeg_encoder::Encoder::new(&mut jpeg, 75)
                .encode(
                    &vec![32; 10000 * usize::from(height)],
                    10000,
                    height,
                    jpeg_encoder::ColorType::Luma,
                )
                .unwrap();
            jpeg
        },
        |output| {
            let replies = view(&[
                open(output, "jpeg-combine"),
                render(1, 1, (64, 64), 1.0, r#"{"intent":"display"}"#),
            ]);
            assert_eq!(replies[1].header["type"], "tile", "{:?}", replies[1].header);
            assert!(replies[1].payload[4 * (32 * 64 + 32)] < 64);
            let pdf = fs::read(output).unwrap();
            assert!(pdf
                .windows(b"/DCTDecode".len())
                .any(|bytes| bytes == b"/DCTDecode"));
        },
    );
}

#[test]
fn combine_bilevel_tiff_at_desktop_reader_limit() {
    check_combine_limit(
        "scan.tif",
        12800,
        &[(1024, 39999, true), (1024, 40001, false)],
        |height| {
            // Classic TIFF with one PackBits strip, grouped in runs of 64 bytes.
            // Every fourth column is white, so no part of the page is solid.
            let strip_bytes = 50 * u32::from(height);
            let tags = [
                (256, 12800),
                (257, u32::from(height)),
                (258, 1),
                (259, 32773),
                (262, 0),
                (273, 98),
                (279, strip_bytes),
            ];
            let mut tiff = b"II*\0\x08\0\0\0\x07\0".to_vec();
            for (tag, value) in tags {
                tiff.extend_from_slice(&u16::to_le_bytes(tag));
                tiff.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
                tiff.extend_from_slice(&value.to_le_bytes());
            }
            tiff.extend_from_slice(&[0; 4]);
            for _ in 0..strip_bytes / 2 {
                tiff.extend_from_slice(&[193, 0xee]);
            }
            tiff
        },
        |output| {
            let replies = view(&[
                open(output, "large-combine"),
                render(1, 1, (64, 64), 1.0, r#"{"intent":"display"}"#),
            ]);
            assert_eq!(replies[1].header["type"], "tile", "{:?}", replies[1].header);
            assert!(replies[1].payload[4 * (32 * 64 + 32)] < 128);
            let request = json!({
                "inputs": [output], "scratch": output.parent().unwrap(), "memoryMb": 1024,
                "job": {"kind": "image-export", "options": {
                    "source": "pdf", "format": "png", "desktop": true, "pageNumbers": [1]
                }}
            });
            let request = serde_json::to_vec(&request).unwrap();
            let event =
                serde_json::to_value(run(&request, &Control::default(), &|_, _| {})).unwrap();
            assert_eq!(event["type"], "result", "{event}");
        },
    );
}

/// Curves are nothing the reader can compile into a drawing.
#[test]
fn a_page_of_many_curves_opens() {
    let scratch = Scratch::new("curves");
    let pdf = scratch.0.join("map.pdf");
    fs::write(&pdf, dense_pdf("0 200 m 5 210 9 220 10 210 c S\n")).unwrap();
    let replies = view(&[open(&pdf, "r"), preview(1, 1)]);
    assert!(
        blue_pixels(&replies[1].payload) > 0,
        "{}",
        replies[1].header
    );
}

#[test]
fn a_highlight_over_a_64mp_scan_renders_and_prints() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write as _;

    let scratch = Scratch::new("marked-64mp-scan");
    let pdf_path = scratch.0.join("marked-scan.pdf");
    let (width, height) = (8100usize, 8000usize);
    let mut row = vec![0u8; width];
    row[3500..].fill(255);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    for _ in 0..height {
        encoder.write_all(&row).unwrap();
    }
    let scan_data = encoder.finish().unwrap();

    let stream = |dict: &str, data: &[u8]| {
        let mut obj = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        obj.extend_from_slice(data);
        obj.extend_from_slice(b"\nendstream");
        obj
    };
    let page_ops = b"q 100 0 0 100 0 0 cm /Scan Do Q";
    let mark_ops = b"/GS gs 1 1 0 rg 40 40 20 20 re f";
    let objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R] >>".to_vec(),
        stream("", page_ops),
        stream(
            "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &scan_data,
        ),
        b"<< /Type /Annot /Subtype /Highlight /F 4 /Rect [40 40 60 60] /AP << /N 7 0 R >> >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Form /BBox [40 40 60 60] /Resources << /ExtGState << /GS << /BM /Multiply /ca 1 >> >> >>",
            mark_ops,
        ),
    ];
    fs::write(&pdf_path, test_pdf(&objects)).unwrap();

    let pixel = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] {
        let at = (y * 100 + x) * 4;
        rgba[at..at + 4].try_into().unwrap()
    };

    // Display path: two adjacent view tiles across the highlight.
    let render_half = |generation: u64, ty: f64| {
        format!(
            r#"{{"render":{{"generation":{generation},"page":1,"matrix":[1,0,0,-1,0,{ty}],"width":100,"height":50,"opaque":true,"slice":{{"intent":"display"}}}}}}"#
        )
    };
    let replies = view(&[
        open(&pdf_path, "marked-scan"),
        render_half(1, 100.0),
        render_half(2, 50.0),
    ]);
    assert_eq!(replies[0].header["type"], "opened", "{}", replies[0].header);
    for (idx, row) in [(1usize, 45usize), (2, 5)] {
        assert_eq!(
            replies[idx].header["type"], "tile",
            "{}",
            replies[idx].header
        );
        assert_eq!(pixel(&replies[idx].payload, 25, row), [0, 0, 0, 255]);
        assert_eq!(pixel(&replies[idx].payload, 50, row), [255, 255, 0, 255]);
        assert_eq!(pixel(&replies[idx].payload, 80, row), [255, 255, 255, 255]);
    }

    // Print tile path (`renderPageTile` with print intent).
    let (_, print_tile) = run_job(
        &scratch.0,
        &[&pdf_path],
        json!({
            "operation": "renderPageTile", "pages": [1],
            "payload": {
                "width": 100, "height": 100, "opaque": true,
                "matrix": [1, 0, 0, -1, 0, 100],
                "slice": {"intent": "print"}, "revision": "print-tile"
            }
        }),
    );
    let print_tile = print_tile.unwrap();
    assert_eq!(pixel(&print_tile, 25, 50), [0, 0, 0, 255]);
    assert_eq!(pixel(&print_tile, 50, 50), [255, 255, 0, 255]);
    assert_eq!(pixel(&print_tile, 80, 50), [255, 255, 255, 255]);

    // Print raster path (`image-export` print job using `ImageBudget::for_job`).
    let print_scratch = scratch.0.join("print");
    fs::create_dir_all(&print_scratch).unwrap();
    let request = json!({
        "inputs": [pdf_path], "scratch": print_scratch,
        "job": {"kind": "image-export", "options": {
            "source": "pdf", "format": "png", "print": true, "desktop": true,
            "pageNumbers": [1], "printDpi": 72,
        }}
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let out = fs::read(print_scratch.join(event["result"]["output"].as_str().unwrap())).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(out));
    let mut reader = decoder.read_info().unwrap();
    let mut rgb = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut rgb).unwrap();
    assert_eq!((info.width, info.height), (100, 100));
    let rgb_at = |x: usize, y: usize| -> [u8; 3] {
        let at = (y * 100 + x) * 3;
        rgb[at..at + 3].try_into().unwrap()
    };
    assert_eq!(rgb_at(25, 50), [0, 0, 0]);
    assert_eq!(rgb_at(50, 50), [255, 255, 0]);
    assert_eq!(rgb_at(80, 50), [255, 255, 255]);
}

#[test]
fn a_large_flate_form_photo_prints_and_a_64mp_scan_renders_under_any_mark() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write as _;

    let scratch = Scratch::new("scan-434-engine");
    let stream = |dict: &str, data: &[u8]| {
        let mut obj = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        obj.extend_from_slice(data);
        obj.extend_from_slice(b"\nendstream");
        obj
    };
    let flate = |row: &[u8], height: usize| {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        for _ in 0..height {
            encoder.write_all(row).unwrap();
        }
        encoder.finish().unwrap()
    };

    // 1. Unmarked 64.8 MP scan (no annotations) renders in both view and print job.
    let mut scan_row = vec![0u8; 8100];
    scan_row[3500..].fill(255);
    let scan_data = flate(&scan_row, 8000);
    let unmarked_path = scratch.0.join("unmarked-scan.pdf");
    let unmarked_objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream("", b"q 100 0 0 100 0 0 cm /Scan Do Q"),
        stream(
            "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &scan_data,
        ),
    ];
    fs::write(&unmarked_path, test_pdf(&unmarked_objects)).unwrap();
    let unmarked_replies = view(&[
        open(&unmarked_path, "unmarked"),
        render(1, 1, (100, 100), 1.0, r#"{"intent":"display"}"#),
    ]);
    assert_eq!(
        unmarked_replies[1].header["type"], "tile",
        "{}",
        unmarked_replies[1].header
    );
    let digest = hex(&Sha256::digest(&unmarked_replies[1].payload));
    println!("UNMARKED_64MP_TILE_SHA256={digest}");
    // Every pixel in the left strip is black and in the right strip is white.
    assert_eq!(
        &unmarked_replies[1].payload[(50 * 100 + 25) * 4..(50 * 100 + 26) * 4],
        &[0, 0, 0, 255]
    );
    assert_eq!(
        &unmarked_replies[1].payload[(50 * 100 + 50) * 4..(50 * 100 + 51) * 4],
        &[255, 255, 255, 255]
    );

    // 2. Under a highlight that cannot be drawn with the rows, the scan is decoded whole.
    let hostile_path = scratch.0.join("hostile-mark.pdf");
    let hostile_objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R] >>".to_vec(),
        stream("", b"q 100 0 0 100 0 0 cm /Scan Do Q"),
        stream(
            "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &scan_data,
        ),
        b"<< /Type /Annot /Subtype /Highlight /F 4 /Rect [40 40 60 60] /AP << /N 7 0 R >> >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Form /BBox [40 40 60 60] /Resources << >>",
            b"[1 1 1 1 1 1 1 1] 0 d 40 40 20 20 re W n 1 1 0 rg 40 40 20 20 re f",
        ),
    ];
    fs::write(&hostile_path, test_pdf(&hostile_objects)).unwrap();
    let hostile_replies = view(&[
        open(&hostile_path, "hostile"),
        render(1, 1, (100, 100), 1.0, r#"{"intent":"display"}"#),
    ]);
    assert_eq!(
        hostile_replies[1].header["type"], "tile",
        "{}",
        hostile_replies[1].header
    );
    assert_eq!(
        &hostile_replies[1].payload[(50 * 100 + 50) * 4..(50 * 100 + 51) * 4],
        &[255, 255, 0, 255]
    );

    // 3. A large Flate picture inside a Form XObject prints.
    let form_photo_path = scratch.0.join("form-photo.pdf");
    let photo_data = flate(&vec![0u8; 6000 * 3], 4000);
    let form_photo_objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Frm 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream("", b"q /Frm Do Q"),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /Photo 6 0 R >> >>",
            b"q 100 0 0 100 0 0 cm /Photo Do Q",
        ),
        stream(
            "/Type /XObject /Subtype /Image /Width 6000 /Height 4000 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &photo_data,
        ),
    ];
    fs::write(&form_photo_path, test_pdf(&form_photo_objects)).unwrap();
    let print_scratch = scratch.0.join("print-form-photo");
    fs::create_dir_all(&print_scratch).unwrap();
    let request = json!({
        "inputs": [form_photo_path], "scratch": print_scratch,
        "job": {"kind": "image-export", "options": {
            "source": "pdf", "format": "png", "print": true, "desktop": true,
            "pageNumbers": [1], "printDpi": 72,
        }}
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
}

#[test]
fn markups_at_all_rotations_and_foreign_forms_over_64mp_scan_render_and_print() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write as _;

    let scratch = Scratch::new("scan-438-rotations");
    let stream = |dict: &str, data: &[u8]| {
        let mut obj = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        obj.extend_from_slice(data);
        obj.extend_from_slice(b"\nendstream");
        obj
    };
    let mut scan_row = vec![0u8; 8100];
    scan_row[3500..].fill(255);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    for _ in 0..8000 {
        encoder.write_all(&scan_row).unwrap();
    }
    let scan_data = encoder.finish().unwrap();

    let assert_has_markups = |pixels: &[u8], stride: usize, label: &str| {
        let mut yellow = 0usize;
        let mut blue = 0usize;
        let mut red = 0usize;
        let mut black = 0usize;
        for px in pixels.chunks_exact(stride) {
            let (r, g, b) = (px[0], px[1], px[2]);
            if r > 200 && g > 200 && b < 50 {
                yellow += 1;
            } else if b > r.saturating_add(40) && b > g.saturating_add(40) {
                blue += 1;
            } else if r > g.saturating_add(40) && r > b.saturating_add(40) {
                red += 1;
            } else if r < 20 && g < 20 && b < 20 {
                black += 1;
            }
        }
        assert!(yellow > 100, "{label}: missing yellow highlight ({yellow})");
        assert!(blue > 10, "{label}: missing blue underline ({blue})");
        assert!(red > 10, "{label}: missing red strikeout ({red})");
        assert!(black > 1000, "{label}: missing black scan half ({black})");
    };

    // 1. EVB Viewer Highlight, Underline, and StrikeOut at 0/90/180/270 deg.
    for rotation in [0u32, 90, 180, 270] {
        let pdf_path = scratch.0.join(format!("marked-rot-{rotation}.pdf"));
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Rotate {rotation} /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R 7 0 R 8 0 R] >>"
        );
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            page_dict.into_bytes(),
            stream("", b"q 100 0 0 100 0 0 cm /Scan Do Q"),
            stream(
                "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
                &scan_data,
            ),
            b"<< /Type /Annot /Subtype /Highlight /F 4 /Rect [50 70 90 85] /QuadPoints [50 85 90 85 50 70 90 70] /C [1 1 0] /CA 1 >>".to_vec(),
            b"<< /Type /Annot /Subtype /Underline /F 4 /Rect [50 45 90 60] /QuadPoints [50 60 90 60 50 45 90 45] /C [0 0 1] /CA 1 >>".to_vec(),
            b"<< /Type /Annot /Subtype /StrikeOut /F 4 /Rect [50 20 90 35] /QuadPoints [50 35 90 35 50 20 90 20] /C [1 0 0] /CA 1 >>".to_vec(),
        ];
        fs::write(&pdf_path, test_pdf(&objects)).unwrap();

        let replies = view(&[
            open(&pdf_path, &format!("rot-{rotation}")),
            render(1, 1, (100, 100), 1.0, r#"{"intent":"display"}"#),
        ]);
        assert_eq!(
            replies[1].header["type"], "tile",
            "rot {rotation} display: {}",
            replies[1].header
        );
        assert_has_markups(&replies[1].payload, 4, &format!("rot {rotation} display"));

        let print_scratch = scratch.0.join(format!("print-rot-{rotation}"));
        fs::create_dir_all(&print_scratch).unwrap();
        let request = json!({
            "inputs": [&pdf_path], "scratch": print_scratch,
            "job": {"kind": "image-export", "options": {
                "source": "pdf", "format": "png", "print": true, "desktop": true,
                "pageNumbers": [1], "printDpi": 72,
            }}
        });
        let event = serde_json::to_value(run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(event["type"], "result", "rot {rotation} print: {event}");
        let out =
            fs::read(print_scratch.join(event["result"]["output"].as_str().unwrap())).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(out));
        let mut reader = decoder.read_info().unwrap();
        let mut rgb = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!((info.width, info.height), (100, 100));
        assert_has_markups(&rgb, 3, &format!("rot {rotation} print"));
    }

    // 2. Foreign Form under huge caller matrix or huge line width.
    for (label, page_ops) in [
        (
            "huge-matrix",
            b"q 100 0 0 100 0 0 cm /Scan Do Q q 100000 0 0 100000 0 0 cm /Foreign Do Q".as_slice(),
        ),
        (
            "huge-line-width",
            b"q 100 0 0 100 0 0 cm /Scan Do Q q 5000 w /Foreign Do Q".as_slice(),
        ),
    ] {
        let pdf_path = scratch.0.join(format!("foreign-{label}.pdf"));
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Scan 5 0 R /Foreign 6 0 R >> >> /Contents 4 0 R >>".to_vec(),
            stream("", page_ops),
            stream(
                "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
                &scan_data,
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >>",
                b"1 0 0 RG 40 50 m 60 50 l S",
            ),
        ];
        fs::write(&pdf_path, test_pdf(&objects)).unwrap();
        let replies = view(&[
            open(&pdf_path, label),
            render(1, 1, (100, 100), 1.0, r#"{"intent":"display"}"#),
        ]);
        assert_eq!(
            replies[1].header["type"], "tile",
            "{label} display: {}",
            replies[1].header
        );
        let print_scratch = scratch.0.join(format!("print-foreign-{label}"));
        fs::create_dir_all(&print_scratch).unwrap();
        let request = json!({
            "inputs": [&pdf_path], "scratch": print_scratch,
            "job": {"kind": "image-export", "options": {
                "source": "pdf", "format": "png", "print": true, "desktop": true,
                "pageNumbers": [1], "printDpi": 72,
            }}
        });
        let event = serde_json::to_value(run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(event["type"], "result", "{label} print: {event}");
    }

    // 3. Annotation with extreme placement scale (tiny BBox stretched to huge scale).
    let stretched_path = scratch.0.join("stretched-placement.pdf");
    let stretched_objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Scan 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R] >>".to_vec(),
        stream("", b"q 100 0 0 100 0 0 cm /Scan Do Q"),
        stream(
            "/Type /XObject /Subtype /Image /Width 8100 /Height 8000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &scan_data,
        ),
        b"<< /Type /Annot /Subtype /Highlight /F 4 /Rect [40 40 60 60] /AP << /N 7 0 R >> >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 0.0001 0.0001] /Resources << >>",
            b"1 1 0 rg 0 0 0.0001 0.0001 re f",
        ),
    ];
    fs::write(&stretched_path, test_pdf(&stretched_objects)).unwrap();
    let stretched_replies = view(&[
        open(&stretched_path, "stretched"),
        render(1, 1, (100, 100), 1.0, r#"{"intent":"display"}"#),
    ]);
    assert_eq!(
        stretched_replies[1].header["type"], "tile",
        "extreme placement scale: {}",
        stretched_replies[1].header
    );
}

#[test]
fn visible_page_find_and_copy_agree_without_changing_catalog_and_probe() {
    let scratch = Scratch::new("visible-page");
    let path = scratch.0.join("page.pdf");
    let content = "/OC /Draft BDC BT /F 10 Tf 20 250 Td (Draft) Tj ET EMC q 0 0 100 100 re W n BT /F 10 Tf 20 180 Td (Overflow) Tj ET Q BT /F 10 Tf 3 Tr 20 50 Td (Printed) Tj ET";
    fs::write(&path, test_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R] /D << /OFF [6 0 R] >> >> >>",
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F 4 0 R >> /Properties << /Draft 6 0 R >> >> /Contents 5 0 R >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        &format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /OCG /Name (Draft) >>",
    ])).unwrap();
    let words = |data: &Value| -> Vec<String> {
        data["content"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["str"].as_str())
            .flat_map(str::split_whitespace)
            .map(str::to_owned)
            .collect()
    };
    let search = |purpose: &str| {
        let dir = Scratch::new(purpose);
        let request = json!({"inputs":[&path],"scratch": &dir.0,
            "job":{"kind":"search","options":{"op":"text","purpose":purpose,"pages":[1]}}});
        let event = serde_json::to_value(run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(event["type"], "result", "{event}");
        let bytes = fs::read(dir.0.join(event["result"]["output"].as_str().unwrap())).unwrap();
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        words(&page[1])
    };
    for purpose in ["catalog", "ocr-probe"] {
        assert_eq!(search(purpose), ["Draft", "Overflow", "Printed"]);
    }
    let query = json!({"read":{"generation":1,"operation":"readViewerData","payload":{
    "kind":"text","pageNumber":1,"includeGlyphlessFonts":true,"options":{
      "textBox":"visible","includeMarkedContent":true,"disableNormalization":true,
      "omitUnmappedText":true,"includeCharMetrics":true
    }}}});
    let replies = view(&[open(&path, "v1"), query.to_string()]);
    let copy = words(&replies[1].header["data"]);
    assert_eq!(search("visible-search"), copy);
    assert_eq!(copy, ["Printed"]);
}

#[test]
fn an_idle_reader_releases_prepared_pages_while_keeping_interned_edits() {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::time::Duration;

    let scratch = Scratch::new("idle-release");
    let pdf = scratch.0.join("page.pdf");
    fs::write(&pdf, freetext_pdf()).unwrap();
    let (_, appearance) = run_job(
        &scratch.0,
        &[],
        json!({"operation": "textBoxAppearance", "payload": {
            "page": {"view": [0, 0, 128, 128], "rotation": 0, "userUnit": 1},
            "textBoxes": [{"textBox": {
                "pageIndex": 0, "stableKey": "box-0", "text": "Hello",
                "rect": [8, 8, 120, 120], "rotation": 0, "fontSize": 12, "color": [200, 0, 0]
            }}],
        }}),
    );
    let document = base64(&appearance.unwrap());
    let digest = hex(&Sha256::digest(document.as_bytes()));
    let interned_slice = json!({"intent": "display", "edits": {
        "documents": [format!("sha256:{digest}")],
        "entries": [{"action": "append", "id": "idle", "appearanceDocument": 0, "appearanceIndex": 0}]
    }})
    .to_string();

    let (input, mut requests) = std::io::pipe().unwrap();
    let (replies_pipe, output) = std::io::pipe().unwrap();
    let (idle_tx, idle_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        evb_engine::view::serve_with_idle_timeouts(
            BufReader::new(input),
            output,
            Duration::from_millis(25),
            Duration::from_millis(80),
            || {},
            move || {
                let _ = idle_tx.send(evb_pdf_page_ops::prepared_tile_page_bytes());
            },
        )
        .unwrap();
    });

    let mut replies = BufReader::new(replies_pipe);
    let mut send = |line: &str| -> Reply {
        requests.write_all(line.as_bytes()).unwrap();
        requests.write_all(b"\n").unwrap();
        requests.flush().unwrap();
        let mut header_line = String::new();
        replies.read_line(&mut header_line).unwrap();
        let header: Value = serde_json::from_str(&header_line).unwrap();
        let bytes = header["bytes"].as_u64().unwrap() as usize;
        let mut payload = vec![0; bytes];
        replies.read_exact(&mut payload).unwrap();
        Reply { header, payload }
    };

    assert_eq!(send(&open(&pdf, "r")).header["type"], "opened");
    idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("idle release after open");
    let intern = json!({"intern": {"digest": digest, "document": document}}).to_string();
    assert_eq!(send(&intern).header["type"], "interned");
    idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("idle release after intern");

    let first = send(&render(1, 1, (128, 128), 1.0, &interned_slice));
    assert_eq!(first.header["type"], "tile");
    assert_eq!(first.header["reused"], false);

    // Wait for the idle release to fire automatically without sending Release.
    let cached_after_idle = idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("idle cache release did not fire while queue was empty");
    assert_eq!(
        cached_after_idle, 0,
        "idle release must drop prepared tile pages"
    );

    // Rendering again after idle re-prepares cleanly, keeps the interned
    // appearance intact, and produces identical pixels.
    let second = send(&render(2, 1, (128, 128), 1.0, &interned_slice));
    assert_eq!(second.header["type"], "tile", "{}", second.header);
    assert_eq!(second.header["reused"], false);
    assert_eq!(second.payload, first.payload);

    assert_eq!(send(r#""close""#).header["type"], "closed");
    drop(requests);
    server.join().unwrap();
}
