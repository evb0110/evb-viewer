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
}

impl KeptCause {
    fn name(self) -> &'static str {
        match self {
            Self::OtherProgram => "other-program",
            Self::FailedSave => "failed-save",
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

/// Sets a damaged file aside, so that the start can name its place (`Untold::with_lists`).
pub(crate) fn check(profile: &Path) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    read_to_change(&path(profile)).map(drop)
}

/// Whether `name` is a damaged file of notices that was set aside.
pub(super) fn is_aside(name: &str) -> bool {
    name.strip_prefix(FILE_NAME)
        .is_some_and(|rest| rest.starts_with('.') && rest.ends_with(".corrupt"))
}

/// Reads the notice map to change it. A damaged file is set aside and starts empty, as the old app
/// starts over; one that cannot be read fails, so an update never overwrites its notices.
fn read_to_change(file: &Path) -> io::Result<BTreeMap<String, String>> {
    match read_map(file) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            let aside = crate::shell::settings::quarantine_corrupt_file(file)?;
            log::warn!(
                "The list of kept originals is damaged and set aside as {}: {error}",
                aside.display()
            );
            Ok(BTreeMap::new())
        }
        read => read,
    }
}

/// Reads the notice map. Only a missing file is empty, and a damaged one is `InvalidData`.
fn read_map(file: &Path) -> io::Result<BTreeMap<String, String>> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if fsio::is_missing(&error) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let parsed: Value = crate::bounded_json::places_from_slice(&bytes)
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
    [KeptCause::OtherProgram, KeptCause::FailedSave]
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
    let mut notices = read_to_change(&file)?;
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
    let mut notices = read_to_change(&file)?;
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
    let mut notices = read_to_change(&file)?;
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
        })
        .replace("{path}", &display)
}

#[cfg(test)]
mod stable_tests;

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
        assert_eq!(found.len(), 3);
        assert!(!found.contains(&of_book[1]));
        assert_eq!(find(&profile, &dir.join("other.pdf")), [other]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 0.1.637 takes a file it cannot parse for an empty one. Here its bytes stay beside the new file.
    #[test]
    fn a_damaged_notice_file_is_set_aside_and_new_notices_are_kept() {
        let dir = crate::store::testing::scratch("kept-notices-damaged");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let (original, kept) = (dir.join("book.pdf"), dir.join("book (original).pdf"));
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        let notice = KeptOriginal::new(&original, kept, KeptCause::OtherProgram);
        for (round, damaged) in ["{ not valid json", "[]", "null"].into_iter().enumerate() {
            fs::write(path(&profile), damaged).unwrap();
            let remembered = remember(&profile, &notice);
            assert!(remembered.is_ok(), "{damaged}: {remembered:?}");
            assert_eq!(find(&profile, &original), std::slice::from_ref(&notice));
            let aside: Vec<_> = fs::read_dir(&profile)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|e| e == "corrupt"))
                .map(|path| fs::read_to_string(path).unwrap())
                .collect();
            assert_eq!(aside.len(), round + 1);
            assert!(aside.iter().any(|text| text == damaged));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_notice_file_that_cannot_be_read_stays() {
        let dir = crate::store::testing::scratch("kept-notices-err");
        let file = path(&dir);
        fs::create_dir(&file).unwrap();
        let notice = KeptOriginal::new(
            &dir.join("book.pdf"),
            dir.join("book (original).pdf"),
            KeptCause::OtherProgram,
        );
        assert!(remember(&dir, &notice).is_err());
        assert!(file.is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 0.1.637 skips a value that is not a path, and its own file reads as it is.
    #[test]
    fn a_notice_of_stable_stays_beside_an_odd_one() {
        let dir = crate::store::testing::scratch("kept-notices-stable");
        let written: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/stable-0.1.637/kept-original-notices.json.fixture"
        ))
        .unwrap();
        let (_, kept) = written.as_object().unwrap().iter().next().unwrap();
        let name = Path::new(kept.as_str().unwrap()).file_name().unwrap();
        let (original, kept) = (dir.join("first.pdf"), dir.join(name));
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        let mut stored = Map::new();
        stored.insert(normalize_key(&original), kept.to_str().unwrap().into());
        stored.insert("/odd.pdf".into(), Value::Null);
        fs::write(path(&dir), Value::Object(stored).to_string()).unwrap();
        let notice = KeptOriginal::new(&original, kept, KeptCause::OtherProgram);
        assert_eq!(find(&dir, &original), [notice]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn half_a_character_in_a_path_does_not_name_its_neighbour() {
        let dir = crate::store::testing::scratch("kept-notices-half");
        let write = |name: &str| {
            fs::write(dir.join(name), b"%PDF-1.4\n").unwrap();
            dir.join(name)
        };
        let neighbour = write("half \u{fffd}.pdf");
        let kept = write("half \u{fffd} (original).pdf");
        let whole = write("whole.pdf");
        let of = |pdf: &Path| KeptOriginal::new(pdf, kept.clone(), KeptCause::OtherProgram);
        remember(&dir, &of(&neighbour)).unwrap();
        remember(&dir, &of(&whole)).unwrap();
        let text = fs::read_to_string(path(&dir)).unwrap();
        fs::write(path(&dir), text.replace('\u{fffd}', r"\ud83d")).unwrap();
        assert_eq!(find(&dir, &neighbour), []);
        assert_eq!(find(&dir, &whole), []);
        // What it says stays beside a new notice.
        let copy = write("whole (original).pdf");
        let new = KeptOriginal::new(&whole, copy, KeptCause::FailedSave);
        remember(&dir, &new).unwrap();
        assert_eq!(find(&dir, &whole), [new]);
        assert_eq!(read_map(&path(&dir)).unwrap().len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }
}
