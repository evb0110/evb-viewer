use evb_engine::{run, run_with_progress, Control};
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

// Images are read several at a time. The count a failed run ends on is the file to name.
#[test]
fn a_damaged_picture_in_a_batch_is_the_one_the_count_stops_at() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let w01 = root.join("tests/fixtures/browser/image-combine-w01");
    let good = w01.join("bmp-24-300dpi.bmp");
    let bad = w01.join("bad-truncated.webp");
    let missing = w01.join("not-there.png");
    let book = root.join("tests/fixtures/release/packaged-core-smoke.pdf");
    let scratch = std::env::temp_dir().join(format!("evb-damaged-batch-{}", std::process::id()));
    let with = |damaged: &[(usize, &PathBuf)], first: &PathBuf| {
        let mut files = vec![good.clone(); 12];
        files[0] = first.clone();
        for (at, file) in damaged {
            files[*at] = (*file).clone();
        }
        files
    };
    for (case, files, failed) in [
        ("one", with(&[(6, &bad)], &good), 6),
        ("two in one batch", with(&[(5, &bad), (6, &bad)], &good), 5),
        (
            "unreadable after damaged",
            with(&[(5, &bad), (6, &missing)], &good),
            5,
        ),
        ("unreadable", with(&[(6, &missing)], &good), 6),
        ("after a PDF", with(&[(7, &bad)], &book), 7),
    ] {
        let request = json!({
            "inputs": files, "scratch": scratch, "cores": 4,
            "job": { "kind": "images-to-pdf", "options": { "names": files } }
        });
        let last = std::cell::Cell::new(0);
        let outcome = run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|done, _| last.set(done),
        );
        let outcome = serde_json::to_value(outcome).unwrap();
        assert_eq!(outcome["type"], "error", "{case}: {outcome}");
        assert_eq!(last.get(), failed, "{case}: {outcome}");
        let _ = fs::remove_dir_all(&scratch);
    }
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
    let result = result_of(&json!({
        "inputs": names.map(|name| root.join(name)), "scratch": scratch,
        "job": { "kind": "images-to-pdf", "options": { "names": names } }
    }));
    let output = scratch.join(result["output"].as_str().unwrap());
    let dir = output.parent().unwrap();
    let part = |i| fs::read(dir.join(format!("part-{i}"))).unwrap();
    let original = fs::read(root.join(names[0])).unwrap();
    let parts = [original, part(1), part(2), part(3)];
    let sources = parts
        .each_ref()
        .map(|part| (part.as_slice(), part.len() as u64));
    let mut memory = Vec::new();
    evb_pdf_page_ops::merge_sources(&sources, &mut memory).unwrap();
    let disk = fs::read(output).unwrap();
    fs::remove_dir_all(scratch).unwrap();
    let without_id = |mut pdf: Vec<u8>| {
        let id = pdf.windows(4).rposition(|bytes| bytes == b"/ID[").unwrap() + 4;
        let end = id + pdf[id..].iter().position(|&byte| byte == b']').unwrap();
        pdf.drain(id..end);
        pdf
    };
    assert!(without_id(disk) == without_id(memory));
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

#[test]
fn a_check_agrees_with_the_combine_it_stands_for() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let scratch = std::env::temp_dir().join(format!("evb-check-only-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let pdf = fs::read(root.join("release/packaged-core-smoke.pdf")).unwrap();
    let djvu = fs::read(root.join("djvu/sources/color-text-stamps-maps.djvu")).unwrap();
    let cut = |bytes: &[u8]| bytes[..bytes.len() * 2 / 3].to_vec();
    for (name, bytes, is_good) in [
        ("cut.pdf", cut(&pdf), false),
        ("cut.djvu", cut(&djvu), false),
        ("cut.tif", cut(&tiff(3)), false),
        ("wrong.png", pdf.clone(), false),
        ("book.pdf", pdf, true),
        ("book.djvu", djvu, true),
        ("scan.tif", tiff(3), true),
    ] {
        let file = scratch.join(name);
        fs::write(&file, bytes).unwrap();
        let [checked, combined] = [true, false].map(|check_only| {
            let request = json!({ "inputs": [&file], "scratch": &scratch, "job": {
                "kind": "images-to-pdf", "options": { "names": [name], "checkOnly": check_only }
            } })
            .to_string();
            serde_json::to_value(run(request.as_bytes(), &Control::default(), &|_, _| {})).unwrap()
        });
        let pages = |event: &Value| event["result"]["report"]["pageCount"].as_u64();
        assert_eq!(pages(&checked), pages(&combined), "{name}: {combined}");
        assert_eq!(pages(&checked).is_some(), is_good, "{name}: {checked}");
        assert_ne!(checked["code"], "io", "{name}: {checked}");
    }
    fs::remove_dir_all(scratch).unwrap();
}
