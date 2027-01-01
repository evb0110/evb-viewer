//! The installed copies of the app, and what is left of EVB Viewer Next. Its last
//! version installs EVB Viewer with code of its own and stays installed.
//!
//! Nothing here touches a profile.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

use crate::ReleaseTag;

/// An installed EVB Viewer that is the native app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Native {
    pub app: PathBuf,
    /// Its registered version, if it is one of ours.
    pub version: Option<ReleaseTag>,
}

/// Read-only discovery for the action offered after the work has moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextApp {
    Missing,
    Installed(PathBuf),
    /// A Windows uninstaller might delete files that belong to the reader.
    CheckFolder(PathBuf),
    Unreadable(PathBuf),
    /// The exact bundle that version 0.2.0 moved aside.
    Hidden(PathBuf),
}

#[cfg(windows)]
pub use crate::windows::successor::installed_next;

#[cfg(target_os = "macos")]
pub use crate::macos::successor::{hidden_next, next_bundle_in};

/// Only suggest the package manager for a Next executable it owns.
#[cfg(target_os = "linux")]
pub fn next_package(root: &Path) -> Option<PathBuf> {
    let exe = "/opt/EVB Viewer Next/evb-viewer-next";
    let path = root.join(&exe[1..]);
    let list = root.join("var/lib/dpkg/info/evb-viewer-next.list");
    (path.is_file()
        && std::fs::read_to_string(list)
            .ok()?
            .lines()
            .any(|name| name == exe))
    .then_some(path)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn finding_the_next_package_leaves_its_program_in_place() {
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join("opt/EVB Viewer Next/evb-viewer-next");
    let list = root.path().join("var/lib/dpkg/info/evb-viewer-next.list");
    for file in [&exe, &list] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    }
    std::fs::write(&exe, "program").unwrap();
    assert_eq!(next_package(root.path()), None);
    std::fs::write(&list, "/opt/EVB Viewer Next/evb-viewer-next\n").unwrap();
    assert_eq!(next_package(root.path()).as_ref(), Some(&exe));
    assert_eq!(std::fs::read(exe).unwrap(), b"program");
}
