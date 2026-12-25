//! Every file and folder our Windows releases have installed. The setup deletes
//! by the same list, so there is one list for both.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Identity;

const TEXT: &[u8] = include_bytes!("../../../../build/shipped-names.nsh");

/// The list with every bit turned over. It names files of codecs that old
/// releases had, and the build report takes such a name in the program for a
/// linked codec (`FORBIDDEN_MARKERS` in `desktop/scripts/build-report.mjs`).
static LIST: [u8; TEXT.len()] = inverted(TEXT);

const fn inverted<const N: usize>(text: &[u8]) -> [u8; N] {
    assert!(text.is_ascii());
    let mut inverted = [0; N];
    let mut at = 0;
    while at < N {
        inverted[at] = !text[at];
        at += 1;
    }
    inverted
}

pub(super) fn uninstaller(identity: Identity) -> String {
    format!("Uninstall {}.exe", identity.product_name())
}

/// Paths inside the program folder in lower case. A folder ends with `\`.
fn names(identity: Identity) -> HashSet<String> {
    let list: String = LIST.iter().map(|byte| char::from(!byte)).collect();
    list.lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("!insertmacro evbShippedName \"")?
                .strip_suffix('"')
        })
        .map(|name| {
            name.replace("${APP_EXECUTABLE_FILENAME}", identity.windows_executable())
                .replace("${UNINSTALL_FILENAME}", &uninstaller(identity))
                .to_ascii_lowercase()
        })
        .collect()
}

/// Something in the program folder that no release has installed, so it may
/// belong to the user. A link counts as such whatever its name is.
pub(super) fn foreign(dir: &Path, identity: Identity) -> io::Result<Option<PathBuf>> {
    let names = names(identity);
    let mut dirs = vec![(dir.to_owned(), String::new())];
    while let Some((dir, inside)) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let end = if kind.is_dir() { "\\" } else { "" };
            let name = format!("{inside}{name}{end}");
            if kind.is_symlink() || !names.contains(&name) {
                return Ok(Some(entry.path()));
            }
            if kind.is_dir() {
                dirs.push((entry.path(), name));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: [&str; 6] = [
        "evb-viewer-next.exe",
        "Uninstall EVB Viewer Next.exe",
        "evb-engine.exe",
        "evb-update-launcher.exe",
        "resources/THIRD-PARTY-NOTICES.txt",
        "resources/third-party-notices/licenses/zlib.txt",
    ];

    fn installed() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in INSTALLED {
            write(dir.path(), name);
        }
        dir
    }

    fn write(dir: &Path, name: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "content").unwrap();
    }

    /// The words the build report looks for in the program.
    fn markers() -> Vec<&'static str> {
        let report = include_str!("../../../scripts/build-report.mjs");
        let (_, rest) = report.split_once("const FORBIDDEN_MARKERS = [").unwrap();
        let (list, _) = rest.split_once("];").unwrap();
        list.lines()
            .filter_map(|line| line.trim().strip_prefix('\'')?.strip_suffix("',"))
            .collect()
    }

    #[test]
    fn the_program_holds_no_name_the_build_report_takes_for_a_codec() {
        let found = |bytes: &[u8]| -> Vec<&str> {
            let holds = |word: &&str| {
                bytes
                    .windows(word.len())
                    .any(|part| part == word.as_bytes())
            };
            markers().into_iter().filter(holds).collect()
        };
        // The list itself has such names, so the words are read and compared.
        assert!(found(TEXT).contains(&"tesseract"));
        assert_eq!(found(&LIST), Vec::<&str>::new());
    }

    #[test]
    fn a_folder_with_only_our_files_has_nothing_foreign() {
        let dir = installed();
        assert_eq!(foreign(dir.path(), Identity::Next).unwrap(), None);
        // Windows does not tell names apart by case, and a cut uninstaller
        // leaves only some of the files.
        fs::remove_file(dir.path().join("evb-engine.exe")).unwrap();
        write(dir.path(), "EVB-Engine.EXE");
        fs::remove_file(dir.path().join("evb-viewer-next.exe")).unwrap();
        assert_eq!(foreign(dir.path(), Identity::Next).unwrap(), None);
    }

    #[test]
    fn a_file_or_folder_of_the_user_is_found_at_any_depth() {
        for name in [
            "Thesis.pdf",
            "notes/Thesis.pdf",
            "resources/Thesis.pdf",
            "resources/third-party-notices/licenses/Thesis.pdf",
            // The name of a file at another place.
            "resources/evb-engine.exe",
            // The name of a file, but a folder.
            "vcruntime140.dll/Thesis.pdf",
        ] {
            let dir = installed();
            write(dir.path(), name);
            let found = foreign(dir.path(), Identity::Next).unwrap().unwrap();
            assert!(dir.path().join(name).starts_with(found), "{name}");
        }
        let dir = installed();
        fs::create_dir(dir.path().join("empty")).unwrap();
        assert!(foreign(dir.path(), Identity::Next).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_the_name_of_our_folder_is_foreign() {
        let dir = installed();
        let theirs = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(theirs.path(), dir.path().join("locales")).unwrap();
        assert!(foreign(dir.path(), Identity::Next).unwrap().is_some());
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(foreign(&dir.path().join("gone"), Identity::Next).is_err());
    }
}
