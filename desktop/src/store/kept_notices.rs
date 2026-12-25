//! Persisted kept-original notices (`electron/file-access/keptOriginalNotices.ts`, ED-24).
//!
//! `<profile>/kept-original-notices.json` maps a normalized original PDF path to the path of the
//! `(original)` copy that an interrupted, failed or conflicted save kept beside it. Notices reappear each
//! time that PDF opens until the reader dismisses them or the kept copy is removed.
//!
//! One PDF can have several copies. Every one but the first that another program's change caused has a key
//! of its own: the PDF's path, the cause and the copy's path, one to a line. Earlier builds keep such an
//! entry when they write the file, and show only the plain one.
use super::fsio;
use crate::shell::catalog::Strings;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const FILE_NAME: &str = "kept-original-notices.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptCause {
    OtherProgram,
    /// A Save replaced the file and then failed, or never finished.
    FailedSave,
    /// A Save could not read the file it replaced, so nothing tells whether that was another version.
    Unchecked,
}

impl KeptCause {
    fn name(self) -> &'static str {
        match self {
            Self::OtherProgram => "other-program",
            Self::FailedSave => "failed-save",
            Self::Unchecked => "unchecked",
        }
    }
}

/// The earlier version of `original` that a Save kept beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptOriginal {
    pub original: PathBuf,
    pub kept: PathBuf,
    pub cause: KeptCause,
}

impl KeptOriginal {
    pub fn new(original: &Path, kept: PathBuf, cause: KeptCause) -> Self {
        Self {
            original: original.to_owned(),
            kept,
            cause,
        }
    }
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE_NAME)
}

/// Normalizes a path for lookup (`normalizePathForLookup`): canonicalize when possible,
/// otherwise absolute lexical normalization, case-folded on case-insensitive platforms.
pub fn normalize_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    #[cfg(windows)]
    {
        raw.replace('/', "\\").to_lowercase()
    }
    #[cfg(target_os = "macos")]
    {
        raw.to_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        raw.into_owned()
    }
}

/// Reads the notice map. Only a missing file starts empty; any other error fails so an update
/// never overwrites unreadable notices.
fn read_map(file: &Path) -> io::Result<BTreeMap<String, String>> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if fsio::is_missing(&error) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let parsed: Value = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let Some(object) = parsed.as_object() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kept-original notices must be a JSON object",
        ));
    };
    Ok(object
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect())
}

fn write_map(file: &Path, notices: &BTreeMap<String, String>) -> io::Result<()> {
    let object: Map<String, Value> = notices
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(object))?;
    bytes.push(b'\n');
    fsio::write_atomic(file, &bytes)
}

/// The cause a key of `original`'s notices names, or `None` for another PDF's key.
fn cause_in(key: &str, original: &str) -> Option<KeptCause> {
    let rest = key.strip_prefix(original)?;
    if rest.is_empty() {
        return Some(KeptCause::OtherProgram);
    }
    let (cause, _) = rest.strip_prefix('\n')?.split_once('\n')?;
    [
        KeptCause::OtherProgram,
        KeptCause::FailedSave,
        KeptCause::Unchecked,
    ]
    .into_iter()
    .find(|known| known.name() == cause)
}

/// The key for a copy that another program's change caused: the plain one unless another copy has it.
fn plain_key(notices: &BTreeMap<String, String>, original: String, kept: &str) -> String {
    if notices.get(&original).is_none_or(|first| first == kept) {
        original
    } else {
        format!("{original}\n{}\n{kept}", KeptCause::OtherProgram.name())
    }
}

/// Remembers a copy a save kept, beside those remembered before.
pub fn remember(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    let original = normalize_key(&notice.original);
    let kept = notice.kept.to_string_lossy().into_owned();
    let key = match notice.cause {
        KeptCause::OtherProgram => plain_key(&notices, original, &kept),
        cause => format!("{original}\n{}\n{kept}", cause.name()),
    };
    notices.insert(key, kept);
    write_map(&file, &notices)
}

/// Adds the notices in `from` to those of `profile`. `rename` gives a path its name here.
pub(super) fn merge(
    from: &Path,
    profile: &Path,
    rename: impl Fn(&str) -> String,
) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    let known = notices.len();
    for (key, kept) in read_map(&path(from))? {
        let named = key
            .strip_suffix(kept.as_str())
            .and_then(|key| key.strip_suffix('\n'))
            .and_then(|key| key.rsplit_once('\n'));
        let kept = rename(&kept);
        let key = match named {
            Some((original, cause)) => format!("{}\n{cause}\n{kept}", rename(original)),
            None => plain_key(&notices, rename(&key), &kept),
        };
        notices.insert(key, kept);
    }
    if notices.len() == known {
        return Ok(());
    }
    write_map(&file, &notices)
}

/// Returns the kept copies recorded for `original` that still exist on disk.
pub fn find(profile: &Path, original: &Path) -> Vec<KeptOriginal> {
    let Ok(notices) = read_map(&path(profile)) else {
        return Vec::new();
    };
    let key = normalize_key(original);
    notices
        .into_iter()
        .filter_map(|(found, kept)| {
            let cause = cause_in(&found, &key)?;
            Some(KeptOriginal::new(original, kept.into(), cause))
        })
        .filter(|notice| fs::metadata(&notice.kept).is_ok())
        .collect()
}

/// Forgets one kept copy once the user dismisses its notice.
pub fn forget(profile: &Path, notice: &KeptOriginal) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    let before = notices.len();
    let original = normalize_key(&notice.original);
    let kept = notice.kept.to_string_lossy();
    notices.retain(|key, path| cause_in(key, &original).is_none() || *path != kept);
    if notices.len() != before {
        write_map(&file, &notices)?;
    }
    Ok(())
}

/// Formats the localized kept-original notice with bidi isolation around the kept file path.
pub fn format_notice(notice: &KeptOriginal, strings: &Strings) -> String {
    let display = format!("\u{2068}{}\u{2069}", notice.kept.display());
    strings
        .text(match notice.cause {
            KeptCause::OtherProgram => "errors.file.recoveryKeptOriginal",
            KeptCause::FailedSave => "errors.file.failedSaveKeptOriginal",
            KeptCause::Unchecked => "errors.file.uncheckedKeptOriginal",
        })
        .replace("{path}", &display)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_find_and_forget_round_trip_and_require_kept_file_on_disk() {
        let dir = crate::store::testing::scratch("kept-notices");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let original = dir.join("book.pdf");
        let kept = dir.join("book (original).pdf");
        fs::write(&original, b"%PDF-1.4\n").unwrap();
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();

        let notice = KeptOriginal::new(&original, kept.clone(), KeptCause::OtherProgram);
        remember(&profile, &notice).unwrap();
        assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));

        // Deleting the kept file hides the notice.
        fs::remove_file(&kept).unwrap();
        assert!(find(&profile, &original).is_empty());

        // Recreating the kept file brings it back until explicitly dismissed.
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));

        forget(&profile, &notice).unwrap();
        assert!(find(&profile, &original).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Every kept copy of one PDF stays listed with its cause until that one is dismissed, and another PDF's
    /// notices are its own.
    #[test]
    fn each_kept_copy_is_remembered_until_it_is_dismissed() {
        let dir = crate::store::testing::scratch("kept-notices-several");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let notice = |pdf: &str, copy: &str, cause| {
            for name in [pdf, copy] {
                fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            }
            KeptOriginal::new(&dir.join(pdf), dir.join(copy), cause)
        };
        let of_book = [
            notice("book.pdf", "book (original).pdf", KeptCause::FailedSave),
            notice("book.pdf", "book (original 2).pdf", KeptCause::FailedSave),
            notice("book.pdf", "book (original 3).pdf", KeptCause::OtherProgram),
            notice("book.pdf", "book (original 4).pdf", KeptCause::OtherProgram),
            notice("book.pdf", "book (original 5).pdf", KeptCause::Unchecked),
        ];
        let other = notice("other.pdf", "other (original).pdf", KeptCause::FailedSave);
        for notice in of_book.iter().chain([&other, &of_book[0]]) {
            remember(&profile, notice).unwrap();
        }
        let found = find(&profile, &dir.join("book.pdf"));
        assert_eq!(found.len(), of_book.len());
        assert!(of_book.iter().all(|notice| found.contains(notice)));

        forget(&profile, &of_book[1]).unwrap();
        let found = find(&profile, &dir.join("book.pdf"));
        assert_eq!(found.len(), of_book.len() - 1);
        assert!(!found.contains(&of_book[1]));
        assert_eq!(find(&profile, &dir.join("other.pdf")), [other]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreadable_notice_file_is_not_overwritten() {
        let dir = crate::store::testing::scratch("kept-notices-err");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let file = path(&profile);
        fs::write(&file, b"{ not valid json").unwrap();
        let original = dir.join("book.pdf");
        let kept = dir.join("book (original).pdf");
        let notice = KeptOriginal::new(&original, kept, KeptCause::OtherProgram);
        assert!(remember(&profile, &notice).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{ not valid json");
        fs::remove_dir_all(&dir).unwrap();
    }
}
