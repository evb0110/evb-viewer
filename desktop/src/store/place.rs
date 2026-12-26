//! What tells whether two paths can be one entry of a drive.
//!
//! One share can be connected twice, and one folder can be mounted in two places. Then no resolved path tells
//! that two names are the same. So a place also has the identity of its folder. A drive of another computer can
//! have other identities under each of its mounts, so two of them only differ for sure within one device.
use super::{lease, reach};
use crate::jobs::files::volume;
use icu_normalizer::DecomposingNormalizerBorrowed;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Place {
    /// As it was asked for and with its folder resolved. A silent drive resolves nothing any more.
    spellings: BTreeSet<String>,
    /// One for all names that some file system takes for the same: the one asked for, and on Windows the long
    /// one that the folder has for it.
    names: BTreeSet<String>,
    /// It looks like the short name that a Windows drive gives a file, and nothing tells the long one.
    is_alias: bool,
    /// The device and the file id. None where the system tells none.
    folder: Option<(u64, u64)>,
    /// Whether it is on a disk of this computer, which has one device however often it is mounted.
    is_local: bool,
}

/// `Place::folder` and `Place::is_local`.
type Folder = (Option<(u64, u64)>, bool);

impl Place {
    /// Asks the drive, unless it is known to be silent.
    pub(super) fn of(path: &Path) -> Self {
        Self::within(&mut BTreeMap::new(), path)
    }

    /// `of` each. An export can have many files in one folder, which is asked once.
    pub(super) fn all<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<Self> {
        let mut folders = BTreeMap::new();
        paths
            .into_iter()
            .map(|path| Self::within(&mut folders, path))
            .collect()
    }

    fn within<'a>(folders: &mut BTreeMap<&'a Path, Folder>, path: &'a Path) -> Self {
        let parent = path.parent().unwrap_or(path);
        let (folder, is_local) = if reach::is_known_silent(path) {
            (None, volume::is_local(parent))
        } else {
            *folders
                .entry(parent)
                .or_insert_with(|| (identity(parent), volume::is_local(parent)))
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let long = if looks_short(&name) && !reach::is_known_silent(path) {
            long_name(path)
        } else {
            None
        };
        Self {
            spellings: lease::spellings(path),
            is_alias: looks_short(&name) && long.is_none(),
            names: (long.iter().map(String::as_str).chain([&*name]))
                .map(any_case)
                .collect(),
            folder,
            is_local,
        }
    }

    /// Whether both can be the same entry. No only where that is sure.
    pub(super) fn may_be(&self, other: &Self) -> bool {
        if !self.spellings.is_disjoint(&other.spellings) {
            return true;
        }
        if !self.is_alias && !other.is_alias && self.names.is_disjoint(&other.names) {
            return false;
        }
        match (self.folder, other.folder) {
            (Some(ours), Some(theirs)) if ours.0 == theirs.0 => ours.1 == theirs.1,
            _ => !self.is_local && !other.is_local,
        }
    }
}

/// Whether `name` has the form of the second name that a Windows drive gives a file with a long one, such as
/// "REPORT~1.PDF". A server can show those to every system.
fn looks_short(name: &str) -> bool {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let number = stem.rsplit_once('~').map(|(_, number)| number);
    stem.chars().count() <= 8
        && extension.chars().count() <= 3
        && number.is_some_and(|it| !it.is_empty() && it.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The name that the folder has for the entry at `path`, which is not followed if it is a link.
#[cfg(windows)]
fn long_name(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW},
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path ends with a zero, `found` is valid for the call to fill, and the handle is closed once.
    let found = unsafe {
        let mut found: WIN32_FIND_DATAW = std::mem::zeroed();
        let handle = FindFirstFileW(path.as_ptr(), &mut found);
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        FindClose(handle);
        found
    };
    let end = found.cFileName.iter().position(|unit| *unit == 0)?;
    String::from_utf16(&found.cFileName[..end]).ok()
}

#[cfg(not(windows))]
fn long_name(_: &Path) -> Option<String> {
    None
}

/// NTFS, APFS and exFAT each fold names in their own way. Whatever one of them takes for equal is equal here.
pub(crate) fn any_case(name: &str) -> String {
    let normal = DecomposingNormalizerBorrowed::new_nfd();
    let folded = normal.normalize(name).to_uppercase().to_lowercase();
    normal.normalize(&folded).into_owned()
}

/// A folder that this user may enter but not list has an identity too.
#[cfg(unix)]
fn identity(folder: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(folder).ok()?;
    (meta.ino() != 0).then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(folder: &Path) -> Option<(u64, u64)> {
    let stat = super::witness::path_stat(folder).ok()??;
    (stat.ino != 0).then_some((stat.dev, stat.ino))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(spelling: &str, folder: Option<(u64, u64)>, is_local: bool) -> Place {
        let name = spelling.rsplit('/').next().unwrap();
        Place {
            spellings: [spelling.to_owned()].into(),
            names: [any_case(name)].into(),
            is_alias: looks_short(name),
            folder,
            is_local,
        }
    }

    #[test]
    fn only_what_is_surely_another_file_is_another_place() {
        let far = |name, folder| place(name, folder, false);
        let near = |name, folder| place(name, folder, true);
        let report = far("/a/Report.pdf", Some((50, 7)));
        for (other, may_be) in [
            // The same folder under another mount of the same device.
            (far("/b/Report.pdf", Some((50, 7))), true),
            (far("/b/REPORT.pdf", Some((50, 7))), true),
            (far("/b/Other.pdf", Some((50, 7))), false),
            (far("/b/Report.pdf", Some((50, 8))), false),
            // Another connection to maybe the same share, or a drive that says nothing.
            (far("/b/Report.pdf", Some((51, 7))), true),
            (far("/b/Report.pdf", Some((51, 9))), true),
            (far("/b/Report.pdf", None), true),
            (far("/b/Other.pdf", None), false),
            (far("/a/Report.pdf", None), true),
            // A short name can be that of any file in the folder.
            (far("/b/REPORT~1.PDF", Some((50, 7))), true),
            (far("/b/REPORT~1.PDF", Some((50, 8))), false),
            (far("/b/REPORT~12.PDF", Some((50, 7))), false),
            (far("/b/Notes~1.text", Some((50, 7))), false),
            // A disk of this computer is the way out.
            (near("/disk/Report.pdf", Some((1, 7))), false),
        ] {
            assert_eq!(report.may_be(&other), may_be, "{other:?}");
            assert_eq!(other.may_be(&report), may_be, "{other:?}");
        }
        let near_report = near("/a/Report.pdf", Some((1, 7)));
        assert!(!near_report.may_be(&near("/b/Report.pdf", Some((2, 7)))));
        assert!(near_report.may_be(&near("/b/Report.pdf", Some((1, 7)))));
        assert_eq!(
            any_case("E\u{301}t\u{e9}.PDF"),
            any_case("\u{e9}T\u{c9}.pdf")
        );
        assert_eq!(
            any_case("\u{3a3}\u{391}\u{3a3}"),
            any_case("\u{3c3}\u{3b1}\u{3c2}")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_tells_its_identity_under_every_name() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&folder, dir.path().join("b")).unwrap();
        let [a, b] = ["a", "b"].map(|name| Place::of(&dir.path().join(name).join("x.pdf")));
        assert!(a.folder.is_some() && a.folder == b.folder);
        assert!(a.is_local);
        assert!(!a.may_be(&Place::of(&dir.path().join("x.pdf"))));
    }
}
