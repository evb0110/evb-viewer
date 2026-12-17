use evb_engine::{run, Control};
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
