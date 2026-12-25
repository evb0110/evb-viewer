use evb_engine::{run, run_with_progress, Control};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, fmt::Write, fs, path::Path};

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

/// A file of `pages` grey 8 by 2 pictures.
fn tiff(pages: u32) -> Vec<u8> {
    let mut out = b"II*\0".to_vec();
    out.extend(8u32.to_le_bytes());
    for page in 1..=pages {
        let entries = [
            (256u16, 8u32),
            (257, 2),
            (258, 8),
            (259, 1),
            (262, 1),
            (273, 0),
            (277, 1),
            (278, 2),
            (279, 16),
        ];
        let strip = out.len() as u32 + 2 + 12 * entries.len() as u32 + 4;
        out.extend((entries.len() as u16).to_le_bytes());
        for (tag, value) in entries {
            out.extend(tag.to_le_bytes());
            out.extend(4u16.to_le_bytes());
            out.extend(1u32.to_le_bytes());
            out.extend(if tag == 273 { strip } else { value }.to_le_bytes());
        }
        out.extend(if page < pages { strip + 16 } else { 0 }.to_le_bytes());
        out.extend([page as u8; 16]);
    }
    out
}

#[test]
fn a_tiff_tells_its_pages_first_and_then_each_page_done() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = std::env::temp_dir().join(format!("evb-tiff-progress-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let scan = scratch.join("scan.tif");
    fs::write(&scan, tiff(3)).unwrap();
    let book = root.join("tests/fixtures/release/packaged-core-smoke.pdf");
    for (inputs, names) in [
        (vec![&scan], vec!["scan.tif"]),
        (vec![&book, &scan], vec!["book.pdf", "scan.tif"]),
    ] {
        let at = names.len() as u32 - 1;
        let request = json!({
            "inputs": inputs, "scratch": scratch,
            "job": { "kind": "images-to-pdf", "options": { "names": names } }
        });
        let told = RefCell::new(Vec::new());
        let outcome = run_with_progress(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|event| told.borrow_mut().push(serde_json::to_value(event).unwrap()),
        );
        let outcome = serde_json::to_value(outcome).unwrap();
        assert_eq!(outcome["type"], "result", "{outcome}");
        let told = told.into_inner();
        assert_eq!(told[0]["phase"], "reading-pages", "{told:?}");
        assert_eq!(
            (&told[0]["input"], &told[0]["pages"]),
            (&json!(at), &json!(3))
        );
        let pages: Vec<_> = told
            .iter()
            .filter(|event| event["phase"] == "pages" && event["page"].is_u64())
            .map(|event| {
                assert_eq!(event["input"], at);
                assert_eq!(
                    (&event["completed"], &event["total"]),
                    (&json!(at), &json!(at + 1))
                );
                event["page"].as_u64().unwrap()
            })
            .collect();
        assert_eq!(pages, [1, 2, 3], "{told:?}");
        // The file count other callers show never goes back and ends at its total.
        let files: Vec<_> = told
            .iter()
            .map(|event| event["completed"].as_u64())
            .collect();
        assert!(files.is_sorted(), "{told:?}");
        assert_eq!(files.last(), Some(&Some(u64::from(at) + 1)));
    }
    fs::remove_dir_all(scratch).unwrap();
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
fn combine_reports_omitted_djvu_text_only_when_requested_and_present() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = std::env::temp_dir().join(format!("evb-combine-text-{}", std::process::id()));
    for (djvu, request_report, expected) in [
        (Some("search-marker.djvu"), true, Some(&Value::Bool(true))),
        (Some("search-marker.djvu"), false, None),
        (Some("bitonal-faint-pencil.djvu"), true, None),
        (None, true, None),
    ] {
        let names = [
            "tests/fixtures/release/packaged-core-smoke.pdf".to_owned(),
            "tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png".to_owned(),
        ];
        let names: Vec<_> = names
            .into_iter()
            .chain(djvu.map(|file| format!("tests/fixtures/djvu/sources/{file}")))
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
            event["result"]["report"].get("sourceTextNotPreserved"),
            expected,
            "{djvu:?}, report requested: {request_report}"
        );
        fs::remove_dir_all(&scratch).unwrap();
    }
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
        assert_eq!(written, 2, "{strategy}");
        let (once, written) = convert(Some(false));
        assert_eq!(written, 0, "{strategy}");
        assert!(once == kept, "{strategy}");
    }
}
