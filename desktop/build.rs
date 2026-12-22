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

    let commit = env::var("EVB_BUILD_GIT_SHA")
        .ok()
        .or_else(|| env::var("GITHUB_SHA").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short=12", "HEAD"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .map(|s| s.chars().take(12).collect::<String>())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=EVB_BUILD_COMMIT={commit}");
    println!("cargo:rerun-if-env-changed=EVB_BUILD_GIT_SHA");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
}
