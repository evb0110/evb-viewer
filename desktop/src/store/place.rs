//! Which lock of `name_locks` stands for a file.
//!
//! No path tells that two names are the same file: one share can be mounted twice, and a drive can have a second,
//! short name for an entry. So only the names in the folder count, and a name that can be a second one of an entry
//! counts as unknown until its folder says what the entry is called.
//!
//! A Save also moves, replaces and removes files that it names after its document. They have the slot of the
//! document, so whoever holds that holds everything the Save can change, before its first step. Two kinds of names
//! do not tell their document: the random ones, which nobody else can mean, and the one with a digest. A file that
//! somebody saves under such a name counts as unknown. An earlier version that stays beside the document gets its
//! name later, by a step that replaces nothing (`publication::keep_original_beside`).
use super::{fsio, reach};
use icu_normalizer::DecomposingNormalizerBorrowed;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

pub(super) type Slots = BTreeSet<u16>;

/// The slots of all `files`: of the name each was asked for by, and of the one its folder has for it. None when
/// that one is not known for sure. Asks the drives, unless they are known to be silent.
pub(super) fn slots(files: &[&Path]) -> Option<Slots> {
    let mut listed = BTreeMap::new();
    let mut slots = Slots::new();
    for file in files {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if let Some(entry) = entry_name(file, &mut listed).ok()? {
            slots.insert(slot(&entry)?);
        }
        slots.insert(slot(&name)?);
        reach::advanced();
    }
    Some(slots)
}

/// One of 4096. None for a name that does not tell its document.
///
/// This is a contract between all versions that can run beside each other. The folding, the names that lead to a
/// document, the digest of the UTF-8 bytes and the number of slots never change: a build that finds another slot
/// would write beside this one. A change needs both slots for as long as a version with the old one is in use.
fn slot(name: &str) -> Option<u16> {
    let mut name = folded(name);
    loop {
        let hidden = name.strip_prefix('.').and_then(|name| {
            name.strip_suffix(".tmp")
                .or_else(|| name.strip_suffix(DISPLACED))
        });
        if hidden.is_some_and(is_id) {
            return None;
        }
        let document = subject(&name);
        if document.len() == name.len() {
            break;
        }
        name = folded(document);
    }
    let digest = Sha256::digest(name);
    Some(u16::from_be_bytes([digest[0], digest[1]]) >> 4)
}

pub(super) const JOURNAL: &str = ".evb-atomic-replace.json";
const DISPLACED: &str = ".evb-replaced";

/// The file whose Save made one named `name`, or `name` itself.
pub(super) fn subject(name: &str) -> &str {
    if let Some(name) = name.strip_suffix(JOURNAL) {
        return name;
    }
    if let Some(name) = name
        .strip_prefix('.')
        .and_then(|name| name.strip_suffix(DISPLACED))
    {
        return name;
    }
    match name.rsplit_once(".bak-") {
        Some((name, id)) if is_id(id) => name,
        _ => name,
    }
}

fn is_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What a drive can take for equal is equal here. NTFS, APFS and exFAT each fold names in their own way, and
/// Windows drops dots and spaces at the end. A folded name stays as it is when it is folded again, as that of a
/// document is inside the name of a helper: a capital sharp s needs two rounds.
fn folded(name: &str) -> String {
    let normal = DecomposingNormalizerBorrowed::new_nfd();
    let mut name = name.to_owned();
    loop {
        let folded = normal
            .normalize(name.trim_end_matches(['.', ' ']))
            .to_uppercase()
            .to_lowercase();
        let folded = normal.normalize(&folded).into_owned();
        if folded == name {
            return name;
        }
        name = folded;
    }
}

/// The names in each folder that was asked, folded.
type Listed<'a> = BTreeMap<&'a Path, BTreeSet<String>>;

/// The name that the folder has for the entry at `path`, which is not followed if it is a link. None where nothing is.
#[cfg(windows)]
fn entry_name<'a>(path: &'a Path, _: &mut Listed<'a>) -> io::Result<Option<String>> {
    if reach::is_known_silent(path) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    long_name(path)
}

/// `entry_name`, asked of the drive.
#[cfg(windows)]
pub(super) fn long_name(path: &Path) -> io::Result<Option<String>> {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW},
    };
    let path = fsio::wide(path)?;
    // SAFETY: the path ends with a zero, `found` is valid for the call to fill, and the handle is closed once.
    let found = unsafe {
        let mut found: WIN32_FIND_DATAW = std::mem::zeroed();
        let handle = FindFirstFileW(path.as_ptr(), &mut found);
        if handle == INVALID_HANDLE_VALUE {
            let error = io::Error::last_os_error();
            return if fsio::is_missing(&error) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        FindClose(handle);
        found
    };
    let end = found.cFileName.iter().position(|unit| *unit == 0);
    let name = &found.cFileName[..end.unwrap_or(found.cFileName.len())];
    let name = String::from_utf16(name).map_err(|_| fsio::invalid("a name is no text"))?;
    Ok(Some(name))
}

/// Here only the list of the folder tells whether it is a second name, which a server or a drive of Windows can have.
/// Then nothing says what the entry is called. A name that is too long for a second one is not asked for. None also
/// for a name that the folder lists, which is the one asked for.
#[cfg(not(windows))]
fn entry_name<'a>(path: &'a Path, listed: &mut Listed<'a>) -> io::Result<Option<String>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !may_be_short(&name) {
        return Ok(None);
    }
    if reach::is_known_silent(path) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if fsio::is_missing(&error) => return Ok(None),
        found => found?,
    };
    let folder = path.parent().unwrap_or(path);
    if !listed.contains_key(folder) {
        // One entry that cannot be read can be the one.
        let names = std::fs::read_dir(folder)?
            .map(|entry| Ok(folded(&entry?.file_name().to_string_lossy())))
            .collect::<io::Result<_>>()?;
        listed.insert(folder, names);
    }
    if listed[folder].contains(&folded(&name)) {
        Ok(None)
    } else {
        Err(fsio::invalid("the folder has another name for this entry"))
    }
}

/// Every second name has at most eight characters, a dot and three more. Not all have a tilde.
#[cfg(not(windows))]
fn may_be_short(name: &str) -> bool {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    stem.chars().count() <= 8 && extension.chars().count() <= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two builds that find different ones would both write. So these numbers never change.
    #[test]
    fn every_build_finds_the_same_slot() {
        for (names, known) in [
            (&["Report.pdf", "REPORT.PDF", "report.pdf. "][..], 0x646),
            (&["E\u{301}t\u{e9}.PDF", "\u{e9}T\u{c9}.pdf"], 0x9ee),
            (&["\u{3a3}\u{391}\u{3a3}", "\u{3c3}\u{3b1}\u{3c2}"], 0x15d),
            (
                &["stra\u{df}e.pdf", "STRASSE.pdf", "STRA\u{1e9e}E.pdf"],
                0xb03,
            ),
            (&["BOOK~1.PDF"], 0xca4),
        ] {
            for name in names {
                assert_eq!(slot(name), Some(known), "{name}");
            }
        }
    }

    /// Whoever holds the document holds what its Save names after it, also after what an earlier Save left.
    #[test]
    fn a_helper_has_the_slot_of_its_document_or_none() {
        const ID: &str = "0123456789abcdef";
        // The last one ends differently alone than before a suffix.
        for document in [
            "Book.pdf",
            ".hidden",
            "\u{3a3}\u{391}\u{3a3}",
            "Stra\u{1e9e}e example.pdf",
        ] {
            for helper in [
                format!(".{document}.evb-replaced"),
                format!("{document}.evb-atomic-replace.json"),
                format!("{document}.bak-{ID}"),
                format!("..{document}.evb-replaced.evb-replaced"),
                format!(".{document}.EVB-REPLACED"),
            ] {
                assert!(slot(document).is_some());
                assert_eq!(slot(&helper), slot(document), "{helper}");
            }
        }
        for random in [
            format!(".{ID}.tmp"),
            format!(".{ID}.evb-replaced"),
            format!(".{ID}.evb-replaced.evb-atomic-replace.json"),
        ] {
            assert_eq!(slots(&[Path::new(&random)]), None, "{random}");
        }
        let others = [".notes.tmp", "Book.pdf.bak-1", "Book.pdf.evb-replaced"];
        for other in others {
            assert_ne!(slot(other), slot("Book.pdf"), "{other}");
        }
    }

    /// Whatever letters a name has, also at its end and before a suffix.
    #[test]
    fn a_folded_name_stays_the_same_and_a_helper_has_the_slot_of_any_document() {
        let mut changed = 0;
        for letter in ('\u{80}'..'\u{30000}').filter(|c| !c.is_control()) {
            let once = folded(&letter.to_string());
            if once.chars().eq([letter]) {
                continue;
            }
            changed += 1;
            assert_eq!(folded(&once), once, "{letter:?}");
            for document in [format!("a{letter}"), format!("{letter}b.pdf")] {
                let helper = format!(".{document}.evb-replaced");
                assert_eq!(slot(&helper), slot(&document), "{document:?}");
            }
        }
        assert!(changed > 10_000, "{changed}");
    }

    #[test]
    fn a_folder_does_not_count_and_an_export_has_the_slots_of_all() {
        let of = |files: &[&str]| slots(&files.iter().map(Path::new).collect::<Vec<_>>());
        assert_eq!(of(&["/a/Report 2026.pdf"]), of(&["/b/REPORT 2026.pdf"]));
        let both = of(&["/a/Report 2026.pdf", "/a/Another one.pdf"]).unwrap();
        assert_eq!(both.len(), 2);
    }

    /// A name that is there and that its folder does not list is a second one of an entry.
    #[cfg(unix)]
    #[test]
    fn a_name_whose_entry_nobody_can_name_is_unknown() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let [short, long] = ["Book.pdf", "A long name.pdf"].map(|name| dir.path().join(name));
        for file in [&short, &long] {
            std::fs::write(file, b"").unwrap();
        }
        assert_eq!(slots(&[&short]), Some([slot("Book.pdf").unwrap()].into()));
        let entry = &mut Listed::from([(dir.path(), [folded("Another.pdf")].into())]);
        assert!(entry_name(&short, entry).is_err());
        // The folder does not say.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
        let is_hidden = std::fs::read_dir(&dir).is_err();
        let [short, long] = [slots(&[&short]), slots(&[&long])];
        let missing = slots(&[&dir.path().join("None.pdf")]);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(short.is_none(), is_hidden);
        assert!(long.is_some() && missing.is_some());
    }
}
