use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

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

    known_sources();

    // The tests that `test_choice` keeps. The others' helpers are then unused.
    println!("cargo:rustc-check-cfg=cfg(some_tests)");
    println!("cargo:rerun-if-env-changed=EVB_TESTS");
    if env::var("EVB_TESTS").is_ok_and(|names| !names.trim().is_empty()) {
        println!("cargo:rustc-cfg=some_tests");
    }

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

/// The names `src/crash_report.rs` may send: our source files, and `NAME-` for each package.
fn known_sources() {
    let mut names = Vec::new();
    for folder in ["src", "crates", "updater/src", "vendor"] {
        println!("cargo:rerun-if-changed={folder}");
        rust_files(Path::new(folder), &mut names);
    }
    println!("cargo:rerun-if-changed=Cargo.lock");
    let lock = fs::read_to_string("Cargo.lock").expect("Cargo.lock is beside Cargo.toml");
    names.extend(
        lock.lines()
            .filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
            .map(|name| format!("{name}-")),
    );
    names.sort();
    names.dedup();
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(out.join("known-sources.txt"), names.join("\n")).expect("OUT_DIR is writable");
}

fn rust_files(folder: &Path, names: &mut Vec<String>) {
    for entry in fs::read_dir(folder).expect("a source folder").flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, names);
        } else if path.extension().is_some_and(|ending| ending == "rs") {
            names.push(path.to_string_lossy().replace('\\', "/"));
        }
    }
}
