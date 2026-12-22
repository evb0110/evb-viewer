use std::{env, process::Command};

fn main() {
    // Node's built-in TypeScript loader reads the existing registries. No pnpm
    // install, second set of translations, or generated file in the source tree.
    for input in [
        "scripts/export-shell.mjs",
        "../packages/i18n-app/messages",
        "../packages/i18n-app/locales.ts",
        "../packages/i18n-core",
        "../packages/contracts/readerCommands.ts",
        "../packages/contracts/ocrLanguages.ts",
        "../packages/contracts/nativePdfMutationAdmission.ts",
        "../packages/contracts/nativePdfIdentityBindings.ts",
    ] {
        println!("cargo:rerun-if-changed={input}");
    }
    let status = Command::new("node")
        .arg("scripts/export-shell.mjs")
        .arg(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .status()
        .expect("Node.js is required to export the desktop locale and command catalog");
    assert!(status.success(), "desktop locale and command export failed");
}
