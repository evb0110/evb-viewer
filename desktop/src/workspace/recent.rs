//! Recent files and the reading position a reader left each one at
//! (`electron/recentFiles.ts`, `electron/recentReadingViews.ts`): `recentFiles.json`
//! in the profile, newest first, at most ten. An open moves its file to the front
//! and keeps its stored view. With `rememberDocumentView` on, a later normal open of
//! the same bytes (same size and modification time) starts at that view. Fit modes
//! are recomputed against the new window, so only a custom zoom value is used.
//!
//! The precedence at open (section 7.1): an explicit target, then a restored
//! session, then this position, then the document's own opening. A personal reading
//! position is never written into the PDF.
use crate::{layout::Anchor, store::fsio};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const LIMIT: usize = 50;
/// Retain reading positions for up to 200 files while showing at most `LIMIT` in Recent Files.
pub const RETAIN_LIMIT: usize = 200;
const FILE: &str = "recentFiles.json";
const MAX_BYTES: u64 = 4 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingView {
    pub current_page: usize,
    pub page_count: usize,
    pub zoom: f64,
    pub zoom_mode: String,
    pub view_mode: String,
    pub continuous_scroll: bool,
    pub view_rotation: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

impl ReadingView {
    /// Whether a document of `pages` pages still has this position.
    pub fn fits(&self, pages: usize) -> bool {
        self.page_count == pages && (1..=pages).contains(&self.current_page)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredView {
    #[serde(flatten)]
    view: ReadingView,
    source_size: u64,
    source_modified_at_ms: f64,
}

/// What the last look at a recent file found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    #[default]
    Present,
    /// It cannot be opened now, but may only be out of reach: its drive or share is away.
    Unreachable,
    /// Its drive answers and the file is not there.
    Gone,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub original_path: String,
    /// A display hint from the last probe. A click always checks again.
    #[serde(skip)]
    pub availability: Availability,
    #[serde(default = "backend")]
    backend: String,
    pub file_name: String,
    timestamp: i64,
    file_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_view: Option<StoredView>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl Entry {
    pub fn timestamp(&self) -> i64 {
        self.timestamp
    }

    pub fn unavailable(&self) -> bool {
        self.availability != Availability::Present
    }

    /// Show the last two directories, extending the suffix for equal
    /// basenames when needed. The display text never participates in opening a file.
    pub fn location(&self, entries: &[Self]) -> String {
        let path = Path::new(&self.original_path);
        let parent = path.parent().unwrap_or(path);
        for ancestor in parent.ancestors().skip(2) {
            let suffix = parent.strip_prefix(ancestor).unwrap();
            if !entries.iter().any(|other| {
                other.file_name == self.file_name
                    && other.original_path != self.original_path
                    && Path::new(&other.original_path)
                        .parent()
                        .is_some_and(|p| p.ends_with(suffix))
            }) {
                return suffix
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/");
            }
        }
        parent
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
}

fn backend() -> String {
    "electron".into()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// The source version a view belongs to: size, and modification time in fractional milliseconds.
pub type Version = (u64, f64);

/// The version a store witness names.
pub fn version_of(witness: &str) -> Option<Version> {
    let (size, modified) = crate::store::witness::size_and_mtime(witness)?;
    Some((size, modified as f64 / 1e6))
}

fn version(path: &Path) -> Option<Version> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_nanos() as f64 / 1e6))
}

pub struct Recent {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
    /// The file's other fields, kept as they were.
    data: Value,
    /// False when the existing file could not be read (other than missing), so a later open does
    /// not overwrite the user's history with a fresh single-item list (W09/W10).
    writable: bool,
    /// What the last `remove_gone` took out, for one Undo.
    removed: Vec<Entry>,
}

impl Recent {
    /// Next tolerates bad entries. An installed handover cannot silently
    /// replace a newer or unreadable list on its first successful open.
    /// Any read error other than a missing file keeps the store read-only so the next open never
    /// overwrites the existing history (W09/W10).
    pub fn load(profile: Option<&Path>, installed: bool) -> io::Result<Self> {
        let path = profile.map(|dir| dir.join(FILE));
        let read = |path: &Path| -> io::Result<Value> {
            let meta = path.symlink_metadata()?;
            if !meta.is_file() || meta.len() > MAX_BYTES {
                return Err(fsio::invalid("invalid recent file list"));
            }
            let data: Value = serde_json::from_slice(&fs::read(path)?)?;
            if !data.is_object()
                || (installed && (data["version"] != 1 || !data["files"].is_array()))
            {
                return Err(fsio::invalid("unsupported recent file list"));
            }
            Ok(data)
        };
        let (data, writable) = match path.as_deref().map(read).transpose() {
            Ok(Some(value)) => (value, true),
            Ok(None) => (serde_json::json!({"version": 1, "files": []}), true),
            Err(error) if fsio::is_missing(&error) => {
                (serde_json::json!({"version": 1, "files": []}), true)
            }
            Err(error) if installed => return Err(error),
            Err(error) => {
                stderr_line!("evb-viewer-next: cannot read recent files list: {error}");
                (serde_json::json!({"version": 1, "files": []}), false)
            }
        };
        let entries: Vec<_> = data["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| serde_json::from_value::<Entry>(file.clone()).ok())
                    .filter(|entry| Path::new(&entry.original_path).is_absolute())
                    .collect()
            })
            .unwrap_or_default();
        if installed
            && (data["files"]
                .as_array()
                .is_some_and(|files| files.len() != entries.len())
                || entries.iter().any(|entry| entry.backend != "electron"))
        {
            return Err(fsio::invalid("unrecognized recent file entry"));
        }
        Ok(Self {
            path,
            entries,
            data,
            writable,
            removed: Vec::new(),
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// True when `recentFiles.json` could not be read due to a non-missing error (W10).
    pub fn load_failed(&self) -> bool {
        !self.writable
    }

    /// Re-reads `recentFiles.json` from disk, recovering after a transient load error (W10).
    pub fn reload(&mut self) -> io::Result<()> {
        let Some(profile) = self.path.as_deref().and_then(Path::parent) else {
            return Ok(());
        };
        let reloaded = Self::load(Some(profile), false)?;
        if reloaded.writable {
            *self = reloaded;
            Ok(())
        } else {
            Err(io::Error::other("recent files list could not be read"))
        }
    }

    /// Removes one entry by exact path and persists the updated list (W10).
    pub fn remove(&mut self, path: &Path) -> io::Result<bool> {
        if !self.writable {
            return Err(io::Error::other(
                "recent files cannot be updated after a load error",
            ));
        }
        let before = self.entries.len();
        self.forget(Some(path))?;
        Ok(self.entries.len() != before)
    }

    pub(super) fn mark(&mut self, path: &str, availability: Availability) -> bool {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.original_path == path && entry.availability != availability)
        {
            entry.availability = availability;
            return true;
        }
        false
    }

    /// Removes the entries known as gone that a new check still finds gone, and saves once.
    /// The others take the new answer. An entry opened since the check was asked for stays.
    pub(super) fn remove_gone(
        &mut self,
        checked: &HashMap<String, Availability>,
    ) -> io::Result<bool> {
        for entry in &mut self.entries {
            if entry.availability == Availability::Gone
                && let Some(now) = checked.get(&entry.original_path)
            {
                entry.availability = *now;
            }
        }
        let previous = self.entries.clone();
        let (removed, kept) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition::<Vec<_>, _>(|entry| {
                entry.availability == Availability::Gone
                    && checked.contains_key(&entry.original_path)
            });
        self.entries = kept;
        if removed.is_empty() {
            return Ok(false);
        }
        if let Err(error) = self.save() {
            self.entries = previous;
            return Err(error);
        }
        self.removed = removed;
        Ok(true)
    }

    /// Puts back what `remove_gone` took out, each at its place in time.
    pub(super) fn restore_removed(&mut self) -> io::Result<()> {
        if self.removed.is_empty() {
            return Ok(());
        }
        let removed = std::mem::take(&mut self.removed);
        let previous = self.entries.clone();
        for entry in &removed {
            if self
                .entries
                .iter()
                .any(|other| other.original_path == entry.original_path)
            {
                continue;
            }
            let place = self
                .entries
                .iter()
                .position(|other| other.timestamp < entry.timestamp)
                .unwrap_or(self.entries.len());
            self.entries.insert(place, entry.clone());
        }
        self.entries.truncate(RETAIN_LIMIT);
        if let Err(error) = self.save() {
            self.entries = previous;
            self.removed = removed;
            return Err(error);
        }
        Ok(())
    }

    fn save(&mut self) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::other(
                "recent files cannot be saved after a load error",
            ));
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        self.data["version"] = self.data["version"].as_u64().unwrap_or(1).into();
        self.data["files"] = serde_json::to_value(&self.entries)?;
        fsio::write_atomic(path, &serde_json::to_vec_pretty(&self.data)?)
    }

    /// An open moves the file to the front, keeping its stored view (`addRecentFile`).
    pub fn opened(&mut self, path: &Path) -> io::Result<bool> {
        if !self.writable {
            return Err(io::Error::other(
                "recent files cannot be updated after a load error",
            ));
        }
        let Some((size, modified)) = version(path) else {
            return Ok(false);
        };
        let original = path.to_string_lossy().into_owned();
        let saved_entries = self.entries.clone();
        let previous = self
            .entries
            .iter()
            .position(|entry| entry.original_path == original)
            .map(|index| self.entries.remove(index));
        self.entries.insert(
            0,
            Entry {
                file_name: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                original_path: original,
                availability: Availability::Present,
                backend: backend(),
                timestamp: now_ms(),
                file_size: size,
                modified_at: Some(modified as i64),
                reading_view: previous
                    .as_ref()
                    .and_then(|entry| entry.reading_view.clone()),
                extra: previous.map(|entry| entry.extra).unwrap_or_default(),
            },
        );
        self.entries.truncate(RETAIN_LIMIT);
        if let Err(error) = self.save() {
            self.entries = saved_entries;
            return Err(error);
        }
        Ok(true)
    }

    /// Remembers where a reader left a file already in the list; never adds one.
    /// `left` is the version the reader saw: a position in bytes another program has replaced since
    /// says nothing about the file now.
    pub fn remember(&mut self, path: &Path, left: Version, view: ReadingView) -> io::Result<bool> {
        let original = path.to_string_lossy();
        if version(path) != Some(left) {
            return Ok(false);
        }
        let (size, modified) = left;
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.original_path == original)
        else {
            return Ok(false);
        };
        let stored = StoredView {
            view,
            source_size: size,
            source_modified_at_ms: modified,
        };
        if entry.reading_view.as_ref() == Some(&stored) {
            return Ok(false);
        }
        entry.reading_view = Some(stored);
        self.save().map(|()| true)
    }

    /// The view a reader left `path` at, when its bytes are the ones it was left on.
    pub fn view(entries: &[Entry], path: &Path) -> Option<ReadingView> {
        let original = path.to_string_lossy();
        let stored = entries
            .iter()
            .find(|entry| entry.original_path == original)?
            .reading_view
            .as_ref()?;
        let (size, modified) = version(path)?;
        (stored.source_size == size && stored.source_modified_at_ms == modified)
            .then(|| stored.view.clone())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.forget(None)?;
        self.removed.clear();
        Ok(())
    }

    fn forget(&mut self, path: Option<&Path>) -> io::Result<()> {
        let previous = std::mem::take(&mut self.entries);
        if let Some(path) = path {
            self.entries = previous
                .iter()
                .filter(|entry| Path::new(&entry.original_path) != path)
                .cloned()
                .collect();
        }
        if previous.len() != self.entries.len()
            && let Err(error) = self.save()
        {
            self.entries = previous;
            return Err(error);
        }
        Ok(())
    }
}

/// A stale availability hint is never a reason to forget a document.
/// A protected file, an I/O error or a directory is not a missing file, nor is one whose disk is away.
pub(super) fn is_missing(path: &Path) -> bool {
    fs::metadata(path).is_err_and(|error| fsio::is_missing(&error)) && volume_mounted(path)
}

pub(super) fn availability(path: &Path) -> Availability {
    if path.is_file() {
        Availability::Present
    } else if is_gone(path) {
        Availability::Gone
    } else {
        Availability::Unreachable
    }
}

/// Stricter than `is_missing`, for removing files nobody has chosen: whatever may be an absent
/// mount is not gone. That is a link that leads nowhere, a desktop share under `/run/user`, or an
/// empty folder, which is what an unmounted disk leaves at a mount point `volume_root` does not know.
fn is_gone(path: &Path) -> bool {
    if !is_missing(path) || path.starts_with("/run/user") {
        return false;
    }
    for place in path.ancestors() {
        match fs::symlink_metadata(place) {
            Err(error) if fsio::is_missing(&error) => {}
            Err(_) => return false,
            Ok(_) => {
                return fs::metadata(place).is_ok()
                    && (cfg!(windows)
                        || volume_root(path).is_some()
                        || fs::read_dir(place).is_ok_and(|mut files| files.next().is_some()));
            }
        }
    }
    false
}

/// Filters recent entries case-insensitively across filename and full path (`StartRecentFiles.vue`).
pub fn filter_entries<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|entry| {
            entry.file_name.to_lowercase().contains(&q)
                || entry.original_path.to_lowercase().contains(&q)
        })
        .collect()
}

/// Formats `timestamp_ms` relative to `now_ms`, matching Stable's `formatRelativeTime` (W10).
pub fn format_relative_time(
    timestamp_ms: i64,
    now_ms: i64,
    strings: &crate::shell::catalog::Strings,
) -> String {
    let diff_ms = now_ms.saturating_sub(timestamp_ms).max(0);
    let seconds = diff_ms / 1_000;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    if days > 0 {
        if days == 1 {
            strings.text("relativeTime.yesterday").to_owned()
        } else {
            strings.count("relativeTime.daysAgo", days as usize)
        }
    } else if hours > 0 {
        if hours == 1 {
            strings.text("relativeTime.oneHourAgo").to_owned()
        } else {
            strings.count("relativeTime.hoursAgo", hours as usize)
        }
    } else if minutes > 0 {
        if minutes == 1 {
            strings.text("relativeTime.oneMinuteAgo").to_owned()
        } else {
            strings.count("relativeTime.minutesAgo", minutes as usize)
        }
    } else {
        strings.text("relativeTime.justNow").to_owned()
    }
}

/// Current wall-clock epoch time in milliseconds for relative-time rendering.
pub fn current_time_ms() -> i64 {
    now_ms()
}

/// The root of the removable or network volume `path` lives on (`getVolumeRoot`): a Windows drive or
/// share, or a macOS /Volumes, Linux /media, /run/media or /mnt mount point above it.
fn volume_root(path: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return path.ancestors().last().map(Path::to_path_buf);
    }
    let depth = ["/run/media", "/media", "/Volumes", "/mnt"]
        .iter()
        .zip([5, 4, 3, 3])
        .find_map(|(top, depth)| path.starts_with(top).then_some(depth))?;
    let parts = path.components();
    (parts.clone().count() > depth).then(|| parts.take(depth).collect())
}

/// `isVolumeMounted`: an empty mount point is on its parent's device, a mounted volume on its own.
fn volume_mounted(path: &Path) -> bool {
    let Some(root) = volume_root(path) else {
        return true;
    };
    let Ok(mounted) = fs::metadata(&root) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        root.parent()
            .and_then(|parent| fs::metadata(parent).ok())
            .is_some_and(|parent| parent.dev() != mounted.dev())
    }
    #[cfg(not(unix))]
    {
        // A Windows drive or share answers only while it is there.
        let _ = mounted;
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The root of a volume that is not there.
    pub(in crate::workspace) fn absent_volume() -> PathBuf {
        if cfg!(windows) {
            ('D'..='Z')
                .map(|drive| PathBuf::from(format!(r"{drive}:\")))
                .find(|root| fs::metadata(root).is_err())
                .unwrap()
        } else {
            PathBuf::from("/Volumes/evb-absent-disk")
        }
    }

    fn view(page: usize) -> ReadingView {
        ReadingView {
            current_page: page,
            page_count: 80,
            zoom: 1.5,
            zoom_mode: "custom".into(),
            view_mode: "single".into(),
            continuous_scroll: true,
            view_rotation: 0,
            anchor: Some(Anchor::page_start(page)),
        }
    }

    #[test]
    fn missing_history_entries_are_removed_by_exact_path_only() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first/Fixtures/Synthetic PDFs/same.pdf");
        let second = dir.path().join("second/Fixtures/Synthetic PDFs/same.pdf");
        let mut recent = Recent::load(Some(dir.path()), false).unwrap();
        for file in [&first, &second] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "present").unwrap();
            recent.opened(file).unwrap();
        }
        assert_eq!(
            recent.entries()[0].location(&recent.entries()[..1]),
            "Fixtures/Synthetic PDFs"
        );
        assert_eq!(
            recent.entries()[0].location(recent.entries()),
            "second/Fixtures/Synthetic PDFs"
        );
        assert_eq!(
            recent.entries()[1].location(recent.entries()),
            "first/Fixtures/Synthetic PDFs"
        );
        assert!(
            recent
                .remember(&second, version(&second).unwrap(), view(7))
                .unwrap()
        );
        assert!(!is_missing(&first));
        fs::remove_file(&first).unwrap();
        assert!(recent.mark(&first.to_string_lossy(), Availability::Unreachable));
        assert!(!recent.entries()[0].unavailable());
        assert!(recent.entries()[1].unavailable());
        assert!(is_missing(&first));
        assert!(recent.remove(&first).unwrap());
        assert!(!recent.remove(&first).unwrap());
        let entries = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(entries.entries().len(), 1);
        assert_eq!(entries.entries()[0].original_path, second.to_string_lossy());
        assert_eq!(
            Recent::view(entries.entries(), &second)
                .unwrap()
                .current_page,
            7
        );
        assert_eq!(fs::read(second).unwrap(), b"present");
    }

    #[test]
    fn a_file_on_an_absent_volume_stays_in_the_list() {
        let root = absent_volume();
        let path = root.join("Books").join("book.pdf");
        assert_eq!(volume_root(&path).as_ref(), Some(&root));
        let dir = tempfile::tempdir().unwrap();
        let stored = serde_json::json!({"version": 1, "files": [{
            "originalPath": &path, "fileName": "book.pdf", "timestamp": 1, "fileSize": 9,
        }]});
        fs::write(dir.path().join(FILE), stored.to_string()).unwrap();
        let recent = Recent::load(Some(dir.path()), true).unwrap();
        assert!(!is_missing(&path));
        assert_eq!(availability(&path), Availability::Unreachable);
        assert_eq!(recent.entries().len(), 1);
    }

    #[test]
    fn only_a_file_whose_folder_answers_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().join("there.pdf");
        fs::write(&there, "present").unwrap();
        assert_eq!(availability(&there), Availability::Present);
        assert_eq!(availability(dir.path()), Availability::Unreachable);
        for lost in ["lost.pdf", "deleted folder/lost.pdf"] {
            assert_eq!(availability(&dir.path().join(lost)), Availability::Gone);
        }
        #[cfg(unix)]
        {
            // An unmounted disk leaves its mount point empty.
            let mount = dir.path().join("mount");
            fs::create_dir(&mount).unwrap();
            for lost in ["lost.pdf", "books/lost.pdf"] {
                assert_eq!(availability(&mount.join(lost)), Availability::Unreachable);
            }
            let link = dir.path().join("link");
            std::os::unix::fs::symlink("/Volumes/evb-absent-disk", &link).unwrap();
            assert_eq!(
                availability(&link.join("lost.pdf")),
                Availability::Unreachable
            );
        }
    }

    #[test]
    fn removing_gone_files_is_saved_and_undone_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let files: Vec<_> = ["a", "b", "c", "d"]
            .iter()
            .zip([9, 8, 7, 6])
            .map(|(name, timestamp)| {
                serde_json::json!({
                    "originalPath": path(name), "fileName": name,
                    "timestamp": timestamp, "fileSize": 1,
                })
            })
            .collect();
        let stored = serde_json::json!({"version": 1, "files": files});
        fs::write(dir.path().join(FILE), stored.to_string()).unwrap();
        let mut recent = Recent::load(Some(dir.path()), false).unwrap();
        let names = |recent: &Recent| -> Vec<String> {
            let entries = recent.entries().iter();
            entries.map(|entry| entry.file_name.clone()).collect()
        };
        let saved = || names(&Recent::load(Some(dir.path()), false).unwrap());
        for name in ["a", "b", "c"] {
            assert!(recent.mark(&path(name), Availability::Gone));
        }
        // "c" did not answer the new check, and "d" was never known as gone.
        let checked = HashMap::from([
            (path("a"), Availability::Gone),
            (path("b"), Availability::Gone),
            (path("c"), Availability::Unreachable),
            (path("d"), Availability::Gone),
        ]);
        assert!(recent.remove_gone(&checked).unwrap());
        assert_eq!(names(&recent), ["c", "d"]);
        assert_eq!(saved(), ["c", "d"]);
        assert_eq!(recent.entries()[0].availability, Availability::Unreachable);
        assert!(!recent.remove_gone(&checked).unwrap());

        recent.restore_removed().unwrap();
        assert_eq!(names(&recent), ["a", "b", "c", "d"]);
        assert_eq!(saved(), ["a", "b", "c", "d"]);

        // A cleared list stays cleared.
        assert!(recent.remove_gone(&checked).unwrap());
        recent.clear().unwrap();
        recent.restore_removed().unwrap();
        assert!(names(&recent).is_empty() && saved().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn volume_roots_are_the_mount_points_stable_checks() {
        for (path, root) in [
            ("/Volumes/Disk/a.pdf", Some("/Volumes/Disk")),
            ("/mnt/disk/books/a.pdf", Some("/mnt/disk")),
            ("/media/user/disk/a.pdf", Some("/media/user/disk")),
            ("/run/media/user/disk/a.pdf", Some("/run/media/user/disk")),
            ("/Volumes/a.pdf", None),
            ("/media/user/a.pdf", None),
            ("/home/user/a.pdf", None),
        ] {
            assert_eq!(volume_root(Path::new(path)).as_deref(), root.map(Path::new));
        }
    }

    #[test]
    fn fractional_millisecond_witness_survives_json() {
        // Electron compares Number(mtimeNs) / 1_000_000 exactly. A one-ulp
        // change on reload would drop a valid position for an unchanged file.
        for tick in 0..1024 {
            let ns = 1_797_734_800_000_000_000_u64 + tick * 256;
            let modified = ns as f64 / 1e6;
            let bytes = serde_json::to_vec(&modified).unwrap();
            assert_eq!(serde_json::from_slice::<f64>(&bytes).unwrap(), modified);
        }
    }

    #[test]
    fn opens_move_to_the_front_keep_ten_and_a_view_belongs_to_its_bytes() {
        let dir = crate::store::testing::scratch("recent-files");
        fs::write(
            dir.join(FILE),
            br#"{"version":1,"other":{"kept":true},"files":[{"originalPath":"relative.pdf","fileName":"x","timestamp":1,"fileSize":1},7]}"#,
        )
        .unwrap();
        assert!(Recent::load(Some(&dir), true).is_err());
        let mut recent = Recent::load(Some(&dir), false).unwrap();
        assert!(recent.entries().is_empty());
        let files: Vec<PathBuf> = (0..12)
            .map(|i| {
                let path = dir.join(format!("book {i}.pdf"));
                fs::write(&path, format!("bytes {i}")).unwrap();
                path
            })
            .collect();
        for file in &files {
            recent.opened(file).unwrap();
        }
        assert_eq!(recent.entries().len(), 12);
        assert_eq!(recent.entries()[0].file_name, "book 11.pdf");
        // Reading position is still remembered past the 10-item visible Recent Files cap.
        assert!(
            recent
                .remember(&files[0], version(&files[0]).unwrap(), view(3))
                .unwrap()
        );
        assert_eq!(
            Recent::view(recent.entries(), &files[0])
                .unwrap()
                .current_page,
            3
        );
        assert!(
            recent
                .remember(&files[5], version(&files[5]).unwrap(), view(17))
                .unwrap()
        );
        assert!(
            !recent
                .remember(&files[5], version(&files[5]).unwrap(), view(17))
                .unwrap()
        );
        recent.opened(&files[5]).unwrap();
        let reloaded = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(reloaded.entries()[0].file_name, "book 5.pdf");
        assert_eq!(
            Recent::view(reloaded.entries(), &files[5])
                .unwrap()
                .current_page,
            17
        );
        // Opening more than RETAIN_LIMIT evicts the oldest stored view.
        let mut overflow = reloaded;
        for i in 12..=RETAIN_LIMIT {
            let path = dir.join(format!("book {i}.pdf"));
            fs::write(&path, format!("bytes {i}")).unwrap();
            overflow.opened(&path).unwrap();
        }
        assert_eq!(overflow.entries().len(), RETAIN_LIMIT);
        assert!(Recent::view(overflow.entries(), &files[0]).is_none());
        let reloaded = overflow;
        assert_eq!(reloaded.data["other"]["kept"], true);
        // Other bytes: the position no longer applies.
        fs::write(&files[5], "changed bytes, longer").unwrap();
        assert!(Recent::view(reloaded.entries(), &files[5]).is_none());
        let mut cleared = reloaded;
        cleared.clear().unwrap();
        assert!(Recent::load(Some(&dir), true).unwrap().entries().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_error_other_than_missing_never_overwrites_history() {
        let dir = crate::store::testing::scratch("recent-read-error");
        let list = dir.join(FILE);
        let pdf = dir.join("book.pdf");
        fs::write(&pdf, b"%PDF-1.4\n").unwrap();

        // Corrupt JSON is not treated as an empty writable list.
        fs::write(&list, b"{ broken json").unwrap();
        let mut recent = Recent::load(Some(&dir), false).unwrap();
        assert!(!recent.writable);
        assert!(recent.entries().is_empty());
        assert!(recent.opened(&pdf).is_err());
        assert!(recent.entries().is_empty());
        assert_eq!(fs::read(&list).unwrap(), b"{ broken json");

        // A non-missing OS error (permission denied) leaves the existing history intact.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::remove_file(&list).unwrap();
            let mut initial = Recent::load(Some(&dir), false).unwrap();
            initial.opened(&pdf).unwrap();
            let before = fs::read(&list).unwrap();
            fs::set_permissions(&list, fs::Permissions::from_mode(0o000)).unwrap();
            let readable_as_root = fs::read(&list).is_ok();
            if !readable_as_root {
                let mut blocked = Recent::load(Some(&dir), false).unwrap();
                assert!(!blocked.writable);
                let other = dir.join("other.pdf");
                fs::write(&other, b"%PDF-1.4\n").unwrap();
                assert!(blocked.opened(&other).is_err());
                fs::set_permissions(&list, fs::Permissions::from_mode(0o644)).unwrap();
                assert_eq!(fs::read(&list).unwrap(), before);
            } else {
                fs::set_permissions(&list, fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_one_entry_persists_without_deleting_file_or_other_entries() {
        let dir = crate::store::testing::scratch("recent-remove-one");
        let a = dir.join("alpha.pdf");
        let b = dir.join("beta.pdf");
        fs::write(&a, b"%PDF-1.4\n").unwrap();
        fs::write(&b, b"%PDF-1.4\n").unwrap();
        let mut recent = Recent::load(Some(&dir), false).unwrap();
        recent.opened(&a).unwrap();
        recent.opened(&b).unwrap();
        assert_eq!(recent.entries().len(), 2);

        assert!(recent.remove(&a).unwrap());
        assert!(!recent.remove(&a).unwrap());
        assert!(a.is_file(), "removing from recent never deletes the file");

        let reloaded = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].file_name, "beta.pdf");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_recovers_after_load_error() {
        let dir = crate::store::testing::scratch("recent-reload");
        let list = dir.join(FILE);
        fs::write(&list, b"{ broken").unwrap();
        let mut recent = Recent::load(Some(&dir), false).unwrap();
        assert!(recent.load_failed());
        assert!(recent.reload().is_err());

        let pdf = dir.join("good.pdf");
        fs::write(&pdf, b"%PDF-1.4\n").unwrap();
        fs::remove_file(&list).unwrap();
        recent.reload().unwrap();
        assert!(!recent.load_failed());
        recent.opened(&pdf).unwrap();
        assert_eq!(recent.entries().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn filter_entries_and_relative_time_match_stable() {
        let dir = crate::store::testing::scratch("recent-filter-time");
        let a = dir.join("sub-a").join("Notes.pdf");
        let b = dir.join("sub-b").join("Report.pdf");
        fs::create_dir(a.parent().unwrap()).unwrap();
        fs::create_dir(b.parent().unwrap()).unwrap();
        fs::write(&a, b"%PDF-1.4\n").unwrap();
        fs::write(&b, b"%PDF-1.4\n").unwrap();
        let mut recent = Recent::load(Some(&dir), false).unwrap();
        recent.opened(&a).unwrap();
        recent.opened(&b).unwrap();

        assert_eq!(filter_entries(recent.entries(), "").len(), 2);
        assert_eq!(filter_entries(recent.entries(), "notes").len(), 1);
        assert_eq!(filter_entries(recent.entries(), "sub-b").len(), 1);
        assert!(filter_entries(recent.entries(), "missing").is_empty());

        let strings = crate::shell::catalog::Strings::new(crate::shell::catalog::language("en"));
        let now = 1_800_000_000_000_i64;
        assert_eq!(format_relative_time(now - 5_000, now, &strings), "Just now");
        assert_eq!(
            format_relative_time(now - 65_000, now, &strings),
            "1 minute ago"
        );
        assert_eq!(
            format_relative_time(now - 5 * 60_000, now, &strings),
            "5 minutes ago"
        );
        assert_eq!(
            format_relative_time(now - 3_600_000, now, &strings),
            "1 hour ago"
        );
        assert_eq!(
            format_relative_time(now - 3 * 3_600_000, now, &strings),
            "3 hours ago"
        );
        assert_eq!(
            format_relative_time(now - 24 * 3_600_000, now, &strings),
            "Yesterday"
        );
        assert_eq!(
            format_relative_time(now - 4 * 24 * 3_600_000, now, &strings),
            "4 days ago"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
