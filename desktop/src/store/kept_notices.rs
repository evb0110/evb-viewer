//! Persisted kept-original notices (`electron/file-access/keptOriginalNotices.ts`, ED-24).
//!
//! `<profile>/kept-original-notices.json` maps a normalized original PDF path to the path of the
//! `(original)` copy that an interrupted or conflicted save kept beside it. Notices reappear each
//! time that PDF opens until the reader dismisses them or the kept copy is removed.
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

/// Remembers that an interrupted or conflicted save kept `kept` beside `original`.
pub fn remember(profile: &Path, original: &Path, kept: &Path) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    notices.insert(normalize_key(original), kept.to_string_lossy().into_owned());
    write_map(&file, &notices)
}

/// Adds the notices in `from` for files that `profile` has no notice for.
pub(super) fn merge(from: &Path, profile: &Path) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    let known = notices.len();
    for (original, kept) in read_map(&path(from))? {
        notices.entry(original).or_insert(kept);
    }
    if notices.len() == known {
        return Ok(());
    }
    write_map(&file, &notices)
}

/// Returns the kept copy recorded for `original`, while that file still exists on disk.
pub fn find(profile: &Path, original: &Path) -> Option<PathBuf> {
    let notices = read_map(&path(profile)).ok()?;
    let kept = PathBuf::from(notices.get(&normalize_key(original))?);
    fs::metadata(&kept).ok().map(|_| kept)
}

/// Forgets the notice for `original` once the user dismisses it.
pub fn forget(profile: &Path, original: &Path) -> io::Result<()> {
    let _held = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let file = path(profile);
    let mut notices = read_map(&file)?;
    if notices.remove(&normalize_key(original)).is_some() {
        write_map(&file, &notices)?;
    }
    Ok(())
}

/// Formats the localized kept-original notice with bidi isolation around the kept file path.
pub fn format_notice(kept: &Path, strings: &Strings) -> String {
    let display = format!("\u{2068}{}\u{2069}", kept.display());
    strings
        .text("errors.file.recoveryKeptOriginal")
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

        remember(&profile, &original, &kept).unwrap();
        assert_eq!(find(&profile, &original).as_deref(), Some(kept.as_path()));

        // Deleting the kept file hides the notice.
        fs::remove_file(&kept).unwrap();
        assert_eq!(find(&profile, &original), None);

        // Recreating the kept file brings it back until explicitly dismissed.
        fs::write(&kept, b"%PDF-1.4 old\n").unwrap();
        assert_eq!(find(&profile, &original).as_deref(), Some(kept.as_path()));

        forget(&profile, &original).unwrap();
        assert_eq!(find(&profile, &original), None);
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
        assert!(remember(&profile, &original, &kept).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{ not valid json");
        fs::remove_dir_all(&dir).unwrap();
    }
}
