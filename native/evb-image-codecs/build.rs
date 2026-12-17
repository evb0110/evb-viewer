//! Verify the OpenJPEG archive against its source receipt before linking it on wasm32.
use std::path::Path;

use sha2::{Digest, Sha256};

fn main() {
    const DIRECTORY: &str = "src/jpx_wasm";
    const SCRIPT: &str = "build-openjpeg-wasm32.sh";
    println!("cargo:rerun-if-changed={DIRECTORY}");
    println!("cargo:rerun-if-changed=../../scripts/{SCRIPT}");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
        return;
    }
    let crate_root = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo sets it");
    let crate_root = Path::new(&crate_root);
    println!(
        "cargo:rustc-link-search=native={}",
        crate_root.join(DIRECTORY).display()
    );
    println!("cargo:rustc-link-lib=static=evb_jpx");
    let receipt = std::fs::read(crate_root.join(DIRECTORY).join("SOURCE.json"))
        .unwrap_or_else(|_| panic!("{DIRECTORY}/SOURCE.json is missing; run scripts/{SCRIPT}"));
    let receipt: serde_json::Value = serde_json::from_slice(&receipt)
        .unwrap_or_else(|_| panic!("{DIRECTORY}/SOURCE.json is not JSON"));
    for section in ["inputs", "archive"] {
        let files = receipt[section]
            .as_object()
            .unwrap_or_else(|| panic!("{DIRECTORY}/SOURCE.json has no {section}"));
        for (file, expected) in files {
            let bytes = std::fs::read(crate_root.join(file))
                .unwrap_or_else(|error| panic!("cannot read {file}: {error}"));
            let actual: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert!(
                expected.as_str() == Some(actual.as_str()),
                "{file} differs from its archive's receipt; run scripts/{SCRIPT}"
            );
        }
    }
}
