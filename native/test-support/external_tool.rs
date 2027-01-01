// Locates an external tool that native tests drive as an independent oracle.
// Test targets include this file with `#[path]` or `include!`.

use std::{
    env,
    path::{Path, PathBuf},
};

/// Resolve an external tool strictly from an explicit `override_var` or system
/// `PATH`. App-bundled `resources/` paths are never used; a missing tool fails
/// the test with a message naming `override_var`.
pub fn tool_path(override_var: &str, _bundle: &str, name: &str) -> PathBuf {
    if let Some(raw) = env::var_os(override_var) {
        if !raw.is_empty() {
            let path = PathBuf::from(&raw);
            if path.components().count() == 1 {
                if let Some(resolved) = on_path(&path) {
                    return resolved;
                }
                panic!(
                    "{name} configured via {override_var}={} was not found on PATH; \
                     set {override_var} to an external executable or install {name} on PATH",
                    path.display(),
                );
            }
            assert!(
                !resolves_into_bundled_resource_path(&path),
                "{override_var}={} must not point to app-bundled resources; \
                 set {override_var} to an external {name} binary or unset it to use PATH",
                path.display(),
            );
            assert!(
                path.is_file(),
                "{override_var}={} does not exist; set {override_var} to a valid external {name} executable",
                path.display(),
            );
            return path;
        }
    }
    if let Some(path) = on_path(Path::new(name)) {
        return path;
    }
    panic!(
        "{name} is not on PATH and {override_var} is unset; \
         install {name} on PATH or set {override_var} to an external executable \
         (app-bundled resources are never used)",
    );
}

fn is_bundled_resource_path(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let segments: Vec<&str> = normalized.split('/').collect();
    let has_bundled_segment_pair = segments
        .windows(2)
        .any(|pair| pair == ["resources", "poppler"] || pair == ["macos", "native-tools"]);
    has_bundled_segment_pair
        || normalized.contains(".app/contents/")
        || normalized.contains("/contents/macos/native-tools")
        || normalized.contains("/app.asar")
}

fn resolves_into_bundled_resource_path(path: &Path) -> bool {
    is_bundled_resource_path(path)
        || std::fs::canonicalize(path)
            .map(|resolved| is_bundled_resource_path(&resolved))
            .unwrap_or(false)
}

/// The absolute path of executable `name` in the first `PATH` directory that
/// has it, skipping any app-bundled Poppler resource or `.app/Contents` path.
fn on_path(name: &Path) -> Option<PathBuf> {
    let mut executable = name.as_os_str().to_owned();
    if name.extension().is_none() {
        executable.push(env::consts::EXE_SUFFIX);
    }
    env::split_paths(&env::var_os("PATH")?)
        .filter(|directory| !resolves_into_bundled_resource_path(directory))
        .map(|directory| directory.join(&executable))
        .find(|path| !resolves_into_bundled_resource_path(path) && path.is_file())
        .and_then(|path| std::path::absolute(path).ok())
}
