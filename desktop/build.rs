use std::{env, process::Command};

fn main() {
    // Node's built-in TypeScript loader reads the existing registries. No pnpm
    // install, second set of translations, or generated file in the source tree.
    println!("cargo:rerun-if-changed=scripts/export-shell.mjs");
    let status = Command::new("node")
        .arg("scripts/export-shell.mjs")
        .arg(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .status()
        .expect("Node.js is required to export the desktop locale and command catalog");
    assert!(status.success(), "desktop locale and command export failed");

    println!("cargo:rerun-if-env-changed=EVB_APP_DISTRIBUTION");
    let commit = ["EVB_BUILD_GIT_SHA", "GITHUB_SHA"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
        .map(|value| value.chars().take(12).collect::<String>())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=EVB_BUILD_COMMIT={commit}");
    println!("cargo:rerun-if-env-changed=EVB_BUILD_GIT_SHA");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
}
