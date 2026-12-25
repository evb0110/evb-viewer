use evb_engine::{run, Control};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[test]
fn images_to_pdf() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let golden: Value =
        serde_json::from_str(include_str!("../../protocol-fixtures/images-to-pdf.json")).unwrap();
    let scratch = std::env::temp_dir().join(format!("evb-images-to-pdf-{}", std::process::id()));
    let inputs: Vec<_> = golden["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| root.join(input.as_str().unwrap()))
        .collect();
    let request = json!({
        "inputs": inputs, "scratch": scratch,
        "job": { "kind": "images-to-pdf", "options": {
            "names": golden["names"], "imagePageWidthPoints": golden["imagePageWidthPoints"]
        }}
    });
    let progress = RefCell::new(Vec::new());
    let outcome = run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|done, total| progress.borrow_mut().push((done, total)),
    );
    let event = serde_json::to_value(outcome).unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let result = &event["result"];
    let pdf = fs::read(scratch.join(result["output"].as_str().unwrap())).unwrap();
    fs::remove_dir_all(scratch).unwrap();
    assert_eq!(result["report"]["pageCount"], golden["pageCount"]);
    let mut digest = String::new();
    for byte in Sha256::digest(&pdf) {
        write!(digest, "{byte:02x}").unwrap();
    }
    assert_eq!(digest, golden["sha256"]);
    assert_eq!(progress.into_inner(), [(1, 2), (2, 2)]);
}

// PDF, DjVu and image runs together: the parts wait in scratch and the PDF is the one that
// assembling them in memory made, but for the random `/ID` every merge gets.
#[test]
fn a_mixed_combine_writes_the_same_pdf_from_parts_on_disk() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = std::env::temp_dir().join(format!("evb-mixed-combine-{}", std::process::id()));
    let names = [
        "tests/fixtures/release/packaged-core-smoke.pdf",
        "tests/fixtures/browser/image-combine-w01/gif-static.gif",
        "tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu",
        "tests/fixtures/browser/image-combine-w01/bmp-24-300dpi.bmp",
    ];
    let request = json!({
        "inputs": names.map(|name| root.join(name)), "scratch": scratch,
        "job": { "kind": "images-to-pdf", "options": { "names": names } }
    });
    let event = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let mut pdf = fs::read(scratch.join(event["result"]["output"].as_str().unwrap())).unwrap();
    fs::remove_dir_all(scratch).unwrap();
    let id = pdf.windows(4).rposition(|bytes| bytes == b"/ID[").unwrap() + 4;
    let end = id + pdf[id..].iter().position(|&byte| byte == b']').unwrap();
    pdf.drain(id..end);
    let mut digest = String::new();
    for byte in Sha256::digest(&pdf) {
        write!(digest, "{byte:02x}").unwrap();
    }
    assert_eq!(
        digest,
        "c4ed9f1117925816feb8c389a3e20d587d45028a3ab4acf76e23fb9bddd4e075"
    );
}

#[test]
fn combine_reports_lost_djvu_text_only_when_requested_and_present() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = std::env::temp_dir().join(format!("evb-combine-text-{}", std::process::id()));
    let source = |file: &str| root.join("tests/fixtures/djvu/sources").join(file);
    let damaged = std::env::temp_dir().join(format!("evb-lost-text-{}.djvu", std::process::id()));
    fs::write(&damaged, damaged_text()).unwrap();
    let named = json!([{ "input": 2, "pages": [1] }]);
    for (djvu, request_report, expected) in [
        (Some(&damaged), true, Some(&named)),
        (Some(&damaged), false, None),
        // Text the PDF keeps is not lost.
        (Some(&source("search-marker.djvu")), true, None),
        (Some(&source("bitonal-faint-pencil.djvu")), true, None),
        (None, true, None),
    ] {
        let names = [
            "tests/fixtures/release/packaged-core-smoke.pdf".to_owned(),
            "tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png".to_owned(),
        ];
        let names: Vec<_> = names
            .into_iter()
            .chain(djvu.map(|file: &PathBuf| file.to_str().unwrap().to_owned()))
            .collect();
        let mut request = json!({
            "inputs": names.iter().map(|name| root.join(name)).collect::<Vec<_>>(),
            "scratch": scratch,
            "job": { "kind": "images-to-pdf", "options": { "names": names } }
        });
        if request_report {
            request["job"]["options"]["reportSourceText"] = json!(true);
        }
        let event = serde_json::to_value(run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap();
        assert_eq!(event["type"], "result", "{event}");
        assert_eq!(
            event["result"]["report"].get("sourceTextLost"),
            expected,
            "{djvu:?}, report requested: {request_report}"
        );
        fs::remove_dir_all(&scratch).unwrap();
    }
    fs::remove_file(damaged).unwrap();
}

/// A one-page DjVu whose text cannot be read.
fn damaged_text() -> Vec<u8> {
    let mut bytes = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/djvu/sources/search-marker.djvu"),
    )
    .unwrap();
    let at = bytes.windows(4).position(|id| id == b"TXTz").unwrap();
    // Read as plain text, the packed bytes claim far more than they hold.
    bytes[at + 3] = b'a';
    bytes
}

fn result_of(request: &Value) -> Value {
    let event = serde_json::to_value(run(
        &serde_json::to_vec(request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    event["result"].clone()
}

#[test]
fn a_converted_djvu_keeps_its_text_in_its_places_and_names_the_pages_that_lost_it() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/djvu/sources");
    let scratch = std::env::temp_dir().join(format!("evb-djvu-text-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let convert = |source: &Path, strategy: &str| {
        let result = result_of(&json!({
            "inputs": [source], "scratch": scratch,
            "job": {"kind": "djvu-to-pdf", "options": {
                "pdfStrategy": strategy, "reportSourceText": true, "resumable": false}},
        }));
        let pdf = scratch.join("converted.pdf");
        fs::rename(scratch.join(result["output"].as_str().unwrap()), &pdf).unwrap();
        (pdf, result["report"].clone())
    };
    let pages = |pdf: &Path, pages: &[u32]| {
        result_of(&json!({
            "inputs": [pdf], "scratch": scratch,
            "job": {"kind": "pdf-operation", "options": {"operation": "ocrTextVisibility",
                "afterPage": 0, "pages": pages, "payload": "with-evb-ocr-text"}},
        }))["report"]["data"]["pages"]
            .clone()
    };
    for strategy in ["direct", "compact-djvu-aware"] {
        // 300 by 140 pixels at 100 DPI, so a pixel is 0.72 points.
        let (pdf, report) = convert(&sources.join("two-directions.djvu"), strategy);
        assert_eq!(report["sourceTextNotPreserved"], false, "{report}");
        assert_eq!(report["sourceTextLostPages"], json!([]), "{report}");
        let page = &pages(&pdf, &[1])[0];
        assert_eq!(page["evbOcrLayer"], true, "{page}");
        assert_eq!(page["paintedText"], false, "{page}");
        let lines = page["evbOcrLines"].as_array().unwrap();
        let text: Vec<_> = lines.iter().map(|l| l["text"].as_str().unwrap()).collect();
        assert_eq!(text, ["old maps", "שלום עולם"]);
        let at = |line: usize, key: &str| lines[line][key].as_f64().unwrap() / 0.72;
        assert!((at(0, "left") - 45.0).abs() < 1.0, "{page}");
        assert!((93.0..116.0).contains(&at(0, "baseline")), "{page}");
        assert!((39.0..62.0).contains(&at(1, "baseline")), "{page}");
        for (line, right) in [(0, 165.0), (1, 255.0)] {
            assert!(
                at(line, "left").max(at(line, "right")) < right + 1.0,
                "{page}"
            );
        }

        // Only the first page has text. The second is not an error.
        let (pdf, report) = convert(&sources.join("searchable-mixed-dpi.djvu"), strategy);
        assert_eq!(report["sourceTextLostPages"], json!([]), "{report}");
        let both = pages(&pdf, &[1, 2]);
        assert_eq!(both[0]["evbOcrLines"][0]["text"], "djvuwin", "{both}");
        assert_eq!(both[1]["evbOcrLayer"], false, "{both}");

        let damaged = scratch.join("damaged.djvu");
        fs::write(&damaged, damaged_text()).unwrap();
        let (_, report) = convert(&damaged, strategy);
        assert_eq!(report["pageCount"], 1);
        assert_eq!(report["sourceTextNotPreserved"], true, "{report}");
        assert_eq!(report["sourceTextLostPages"], json!([1]), "{report}");
    }
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn fingerprint() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let golden: Value =
        serde_json::from_str(include_str!("../../protocol-fixtures/fingerprint.json")).unwrap();
    let scratch = std::env::temp_dir().join(format!("evb-fingerprint-{}", std::process::id()));
    let request = json!({
        "inputs": [root.join(golden["path"].as_str().unwrap())], "scratch": scratch,
        "job": { "kind": "fingerprint" },
    });
    let result = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    fs::remove_dir_all(scratch).unwrap();
    assert_eq!(
        result["result"]["report"],
        json!({"bytes":golden["bytes"],"sha256":golden["sha256"]})
    );
}

#[test]
fn save_and_reopen_an_annotation_without_writing_the_input() {
    let scratch = std::env::temp_dir().join(format!("evb-edit-{}", std::process::id()));
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/release/packaged-core-smoke.pdf");
    let original = fs::read(&source).unwrap();
    let run_job = |file: &Path, options: Value| {
        let request = json!({
            "inputs":[file], "scratch":scratch,
            "job":{"kind":"pdf-operation","options":options},
        });
        let response = run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        );
        let event = serde_json::to_value(response).unwrap();
        assert_eq!(event["type"], "result", "{event}");
        event["result"].clone()
    };
    let save = run_job(
        &source,
        json!({
            "operation":"saveMutationsReported",
            "payload":{
                "modifiedAt":"D:20261127120000Z",
                "freeTextNotes":[{
                    "author":"tester", "color":null, "createdAt":1, "pageIndex":0,
                    "stableKey":"roundtrip", "text":"Saved by the document engine",
                    "markerRect":{"height":0.08,"left":0.2,"top":0.2,"width":0.3}
                }]
            }
        }),
    );
    let output = scratch.join(save["output"].as_str().unwrap());
    let bytes = fs::read(&output).unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(bytes.starts_with(&original) && bytes.len() > original.len());
    assert_eq!(save["report"]["appended"], true);
    assert_eq!(save["report"]["pageCount"], 2);
    assert_eq!(save["report"]["bytes"], bytes.len());
    let identity = &save["report"]["data"]["identityBindings"][0];
    assert_eq!(identity["annotationId"], "roundtrip");
    let saved = scratch.join("saved.pdf");
    fs::rename(output, &saved).unwrap();
    let parsed = run_job(&saved, json!({"operation":"parseAnnotationsToSink"}));
    let jsonl = fs::read_to_string(scratch.join(parsed["output"].as_str().unwrap())).unwrap();
    let chunk: Value = serde_json::from_str(jsonl.lines().nth(1).unwrap()).unwrap();
    let note = &chunk["entries"][0];
    assert_eq!(note["contents"], "Saved by the document engine");
    assert_eq!(note["name"], identity["annotationId"]);
    assert_eq!(
        format!("{} {} R", note["objectNumber"], note["generationNumber"]),
        identity["pdfRef"].as_str().unwrap()
    );
    let extracted = run_job(&saved, json!({"operation":"extractPages","pages":[1]}));
    assert_eq!(extracted["report"]["pageCount"], 1);
    assert_eq!(extracted["report"]["appended"], false);
    let selected = scratch.join("selected.pdf");
    fs::rename(
        scratch.join(extracted["output"].as_str().unwrap()),
        &selected,
    )
    .unwrap();
    let read = run_job(&selected, json!({"operation":"readPageSizes"}));
    assert!(read["output"].is_null());
    assert_eq!(read["report"]["data"]["pageCount"], 1);
    fs::remove_dir_all(scratch).unwrap();
}

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
#[test]
fn warm_tile_paints_follow_the_page_transform_appearances_and_source_revision() {
    let scratch = std::env::temp_dir().join(format!("evb-tiles-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let input = scratch.join("doc.pdf");
    let forms = root.join("electron/pdf-preservation/forms.pdf");
    let plain = root.join("release/packaged-core-smoke.pdf");
    fs::copy(&forms, &input).unwrap();
    let paint = |file: &Path, page: u32, intent: &str, offset: i32, revision: Option<&str>| {
        let request = json!({
            "inputs": [file], "scratch": scratch,
            "job": {"kind": "pdf-operation", "options": {
                "operation": "renderPageTile", "pages": [page],
                "payload": {
                    "revision": revision, "slice": {"intent": intent},
                    "width": 306, "height": 396, "opaque": true,
                    "matrix": [0.5, 0, 0, -0.5, offset, 396]
                }
            }}
        });
        let response = run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        );
        let event = serde_json::to_value(response).unwrap();
        assert_eq!(event["type"], "result", "{event}");
        let pixels = fs::read(scratch.join(event["result"]["output"].as_str().unwrap())).unwrap();
        assert_eq!(pixels.len(), 306 * 396 * 4);
        Sha256::digest(pixels)
    };
    let first = Some("first");
    let visible = paint(&input, 1, "display", 0, first);
    let moved = paint(&input, 1, "display", -24, first);
    assert_ne!(visible, moved);
    assert_eq!(moved, paint(&input, 1, "display", -24, None));
    assert_eq!(visible, paint(&input, 1, "display", 0, first));
    assert_ne!(visible, paint(&input, 1, "none", 0, first));
    assert_eq!(visible, paint(&input, 1, "display", 0, first));
    assert_ne!(visible, paint(&input, 2, "display", 0, first));
    assert_eq!(visible, paint(&input, 1, "display", 0, first));
    fs::copy(&plain, &input).unwrap();
    let replaced = paint(&input, 1, "display", 0, Some("second"));
    assert_ne!(visible, replaced);
    assert_eq!(visible, paint(&forms, 1, "display", 0, Some("second")));
    assert_eq!(replaced, paint(&plain, 1, "display", 0, None));
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn a_djvu_conversion_nobody_resumes_writes_the_same_pdf_and_no_checkpoints() {
    fn checkpoints(directory: &Path) -> usize {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    checkpoints(&entry.path())
                } else {
                    usize::from(entry.file_name().to_string_lossy().starts_with("djvu-"))
                }
            })
            .sum()
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu");
    for strategy in ["direct", "compact-djvu-aware"] {
        let convert = |resumable: Option<bool>| {
            let scratch = std::env::temp_dir().join(format!(
                "evb-djvu-resume-{strategy}-{resumable:?}-{}",
                std::process::id()
            ));
            let mut request = json!({
                "inputs": [source], "scratch": scratch,
                "job": {"kind": "djvu-to-pdf", "options": {"pdfStrategy": strategy}},
            });
            if let Some(resumable) = resumable {
                request["job"]["options"]["resumable"] = json!(resumable);
            }
            let event = serde_json::to_value(run(
                &serde_json::to_vec(&request).unwrap(),
                &Control::default(),
                &|_, _| {},
            ))
            .unwrap();
            assert_eq!(event["type"], "result", "{event}");
            let pdf = fs::read(scratch.join(event["result"]["output"].as_str().unwrap())).unwrap();
            let written = checkpoints(&scratch);
            fs::remove_dir_all(scratch).unwrap();
            (pdf, written)
        };
        let (kept, written) = convert(None);
        // The second run in one scratch reads the pages, and their text, from the first.
        let scratch = std::env::temp_dir().join(format!(
            "evb-djvu-resumed-{strategy}-{}",
            std::process::id()
        ));
        for _ in 0..2 {
            let result = result_of(&json!({
                "inputs": [source], "scratch": scratch,
                "job": {"kind": "djvu-to-pdf", "options": {"pdfStrategy": strategy}},
            }));
            let output = scratch.join(result["output"].as_str().unwrap());
            assert!(fs::read(&output).unwrap() == kept, "{strategy}");
            fs::remove_file(output).unwrap();
        }
        fs::remove_dir_all(scratch).unwrap();
        assert_eq!(written, 2, "{strategy}");
        let (once, written) = convert(Some(false));
        assert_eq!(written, 0, "{strategy}");
        assert!(once == kept, "{strategy}");
    }
}

/// Two small uncompressed classic TIFF frames, each with its own IFD and strip.
fn combine_two_frame_tiff(break_second_strip: bool) -> Vec<u8> {
    const ENTRIES: usize = 9;
    const IFD_SIZE: usize = 2 + ENTRIES * 12 + 4;
    const FRAME_SIZE: usize = IFD_SIZE + 2;
    let mut bytes = b"II*\0".to_vec();
    bytes.extend_from_slice(&8u32.to_le_bytes());
    for frame in 0..2usize {
        let ifd = 8 + FRAME_SIZE * frame;
        assert_eq!(bytes.len(), ifd);
        let strip = if break_second_strip && frame == 1 {
            u32::MAX - 1
        } else {
            (ifd + IFD_SIZE) as u32
        };
        bytes.extend_from_slice(&(ENTRIES as u16).to_le_bytes());
        for (tag, kind, value) in [
            (256u16, 4u16, 1u32), // ImageWidth
            (257, 4, 1),          // ImageLength
            (258, 3, 8),          // BitsPerSample
            (259, 3, 1),          // Compression: none
            (262, 3, 1),          // BlackIsZero
            (273, 4, strip),      // StripOffsets
            (277, 3, 1),          // SamplesPerPixel
            (278, 4, 1),          // RowsPerStrip
            (279, 4, 1),          // StripByteCounts
        ] {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.extend_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let next = if frame == 0 {
            (ifd + FRAME_SIZE) as u32
        } else {
            0
        };
        bytes.extend_from_slice(&next.to_le_bytes());
        bytes.extend_from_slice(&[if frame == 0 { 49 } else { 145 }, 0]);
    }
    bytes
}

fn combine_progress_test_root(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("evb-tiff-combine-{name}-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    path
}

fn combine_tiff_request(source: &Path, scratch: &Path) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "inputs": [source],
        "scratch": scratch,
        "cores": 4,
        "memoryMb": 2048,
        "job": { "kind": "images-to-pdf", "options": { "names": ["book.tiff"] } }
    }))
    .unwrap()
}

#[test]
fn combine_tiff_cancel_between_frames_does_not_publish_output() {
    let root = combine_progress_test_root("cancel");
    let source = root.join("book.tiff");
    let scratch = root.join("scratch");
    fs::write(&source, combine_two_frame_tiff(false)).unwrap();
    let token = Control::default();
    let progress = RefCell::new(Vec::new());
    let event = serde_json::to_value(run(
        &combine_tiff_request(&source, &scratch),
        &token,
        &|done, total| {
            progress.borrow_mut().push((done, total));
            if done == 1 {
                token.cancel();
            }
        },
    ))
    .unwrap();
    let published = fs::read_dir(&scratch)
        .unwrap()
        .any(|entry| entry.unwrap().path().join("output").exists());
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(event["type"], "error", "{event}");
    assert_eq!(event["code"], "cancelled", "{event}");
    assert_eq!(progress.into_inner(), [(0, 2), (1, 2)]);
    assert!(!published);
}

#[test]
fn combine_tiff_broken_second_frame_is_explicit_and_unpublished() {
    let root = combine_progress_test_root("broken");
    let source = root.join("book.tiff");
    let scratch = root.join("scratch");
    fs::write(&source, combine_two_frame_tiff(true)).unwrap();
    let event = serde_json::to_value(run(
        &combine_tiff_request(&source, &scratch),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap();
    let published = fs::read_dir(&scratch)
        .unwrap()
        .any(|entry| entry.unwrap().path().join("output").exists());
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(event["type"], "error", "{event}");
    let message = event["message"].as_str().unwrap();
    let input: Value = serde_json::from_str(
        message
            .strip_prefix("EVB_COMBINE_INPUT\n")
            .expect("typed source attribution"),
    )
    .unwrap();
    assert_eq!(input["input"], 0);
    assert_eq!(input["name"], "book.tiff");
    assert_eq!(input["page"], 2);
    assert!(!published);
}

#[test]
fn combine_tiff_mixed_progress_is_stable_and_output_is_complete() {
    let root = combine_progress_test_root("mixed");
    let source = root.join("book.tiff");
    let scratch = root.join("scratch");
    fs::write(&source, combine_two_frame_tiff(false)).unwrap();
    let progress = RefCell::new(Vec::new());
    let event = serde_json::to_value(run(
        &combine_tiff_request(&source, &scratch),
        &Control::default(),
        &|d, t| progress.borrow_mut().push((d, t)),
    ))
    .unwrap();
    assert_eq!(event["type"], "result", "{event}");
    let original = scratch.join(event["result"]["output"].as_str().unwrap());
    let pdf = root.join("part.pdf");
    fs::copy(original, &pdf).unwrap();
    let image = root.join("other.pgm");
    fs::write(&image, b"P5\n1 1\n255\nZ").unwrap();
    let request = json!({
        "inputs": [&pdf, &source, &image],
        "scratch": &scratch,
        "cores": 4,
        "memoryMb": 2048,
        "job": {"kind":"images-to-pdf","options":{"names":["part.pdf","book.tiff","other.pgm"]}}
    });
    let mixed_progress = RefCell::new(Vec::new());
    let mixed = serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|d, t| mixed_progress.borrow_mut().push((d, t)),
    ))
    .unwrap();
    let spills = fs::read_dir(&scratch)
        .unwrap()
        .flat_map(|entry| fs::read_dir(entry.unwrap().path()).unwrap())
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("tiff-"))
        })
        .count();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(event["result"]["report"]["pageCount"], 2);
    assert_eq!(progress.into_inner(), [(0, 2), (1, 2), (2, 2)]);
    assert_eq!(mixed["type"], "result", "{mixed}");
    assert_eq!(mixed["result"]["report"]["pageCount"], 5);
    assert_eq!(
        mixed_progress.into_inner(),
        [(0, 4), (1, 4), (2, 4), (3, 4), (4, 4)]
    );
    assert_eq!(spills, 0);
}
