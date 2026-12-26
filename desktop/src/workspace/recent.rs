//! Recent files and the reading position a reader left each one at
//! (`electron/recentFiles.ts`, `electron/recentReadingViews.ts`): `recentFiles.json`
//! in the profile, newest first. Electron trims that file to ten on its next open, so
//! it holds the newest ten and `recentFiles.older.json`, which Electron never reads,
//! the ones before them. An open moves its file to the front
//! and keeps its stored view. With `rememberDocumentView` on, a later normal open of
//! the same bytes (same size and modification time) starts at that view. Fit modes
//! are recomputed against the new window, so only a custom zoom value is used.
//!
//! The precedence at open (section 7.1): an explicit target, then a restored
//! session, then this position, then the document's own opening. A personal reading
//! position is never written into the PDF.
use crate::{
    bounded_json,
    layout::Anchor,
    store::{fsio, witness},
};
use serde::{Deserialize, Deserializer, Serialize};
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
pub(crate) const FILE: &str = "recentFiles.json";
pub(crate) const OLDER_FILE: &str = "recentFiles.older.json";
/// `RECENT_FILES_LIMIT` of Electron.
const SHARED_LIMIT: usize = 10;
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
    /// The file version itself: another file can have the same size and time. Absent in entries of
    /// Electron and of older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_witness: Option<String>,
    /// The position beside the page, which Electron refuses in `anchor` together with the whole view.
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    beside_page: Option<Anchor>,
}

impl StoredView {
    /// Without a position Electron would refuse too, which costs the entry its position only.
    fn usable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Self>, D::Error> {
        let stored: Option<Self> = bounded_json::usable(deserializer)?;
        Ok(stored.filter(|stored| {
            let view = &stored.view;
            let on_page = |page| (1..=view.page_count).contains(&page);
            on_page(view.current_page)
                && view.anchor.is_none_or(|anchor| on_page(anchor.page))
                && view.zoom > 0.0
                && matches!(view.view_rotation, 0 | 90 | 180 | 270)
        }))
    }

    fn new(mut view: ReadingView, (source_size, source_modified_at_ms): (u64, f64)) -> Self {
        let live = view.anchor;
        if let Some(anchor) = &mut view.anchor {
            for fraction in [
                &mut anchor.page_x_fraction,
                &mut anchor.page_y_fraction,
                &mut anchor.viewport_x_fraction,
                &mut anchor.viewport_y_fraction,
            ] {
                *fraction = fraction.clamp(0., 1.);
            }
        }
        Self {
            beside_page: live.filter(|_| live != view.anchor),
            view,
            source_size,
            source_modified_at_ms,
            source_witness: None,
        }
    }

    fn matches_entry(&self, file_size: u64, modified_at: Option<i64>) -> bool {
        self.source_size == file_size
            && modified_at
                .is_none_or(|modified| self.source_modified_at_ms.trunc() as i64 == modified)
    }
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
    #[serde(deserialize_with = "whole")]
    timestamp: i64,
    #[serde(deserialize_with = "size")]
    file_size: u64,
    #[serde(
        default,
        deserialize_with = "bounded_json::usable",
        skip_serializing_if = "Option::is_none"
    )]
    modified_at: Option<i64>,
    #[serde(
        default,
        deserialize_with = "StoredView::usable",
        skip_serializing_if = "Option::is_none"
    )]
    reading_view: Option<StoredView>,
    /// True only once `reading_view` has been verified against the live file on disk.
    /// Starts false on load so unverified or stale progress is never shown as current.
    #[serde(skip)]
    view_verified: bool,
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

    /// Saved reading page and total pages for Recent Files, omitted on page 1,
    /// single-page files, unknown places, unavailable entries, or unverified/changed files.
    pub fn reading_progress(&self) -> Option<(usize, usize)> {
        if self.unavailable() || !self.view_verified {
            return None;
        }
        let stored = self.reading_view.as_ref()?;
        if !stored.matches_entry(self.file_size, self.modified_at) {
            return None;
        }
        let view = &stored.view;
        (view.page_count > 1 && view.current_page > 1 && view.current_page <= view.page_count)
            .then_some((view.current_page, view.page_count))
    }

    /// Verifies off-thread whether this entry's stored reading view still matches the file on disk.
    pub(super) fn matches_disk_reading_view(&self) -> bool {
        let Some(stored) = &self.reading_view else {
            return false;
        };
        if !stored.matches_entry(self.file_size, self.modified_at) {
            return false;
        }
        let path = Path::new(&self.original_path);
        let Ok(Some(fact)) = witness::path_fact(path) else {
            return false;
        };
        same_source_fact(
            path,
            Some(stored.source_size),
            Some(stored.source_modified_at_ms),
            stored.source_witness.as_deref(),
            &fact,
        )
    }

    /// Show the last two directories, extending the suffix for equal
    /// basenames when needed. The display text never participates in opening a file.
    pub fn location(&self, entries: &[Self]) -> String {
        let path = Path::new(&self.original_path);
        let text = |path: &Path| {
            bounded_json::shown(&path.to_string_lossy()).replace(std::path::MAIN_SEPARATOR, "/")
        };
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
                return text(suffix);
            }
        }
        text(parent)
    }
}

/// JavaScript does not tell `1.0` from `1`.
fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let number = f64::deserialize(deserializer)?;
    if number.fract() != 0.0 {
        return Err(serde::de::Error::custom("not a whole number"));
    }
    Ok(number as i64)
}

/// Electron takes any number, and nothing here depends on it.
fn size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    f64::deserialize(deserializer).map(|size| size as u64)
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
type Version = (u64, f64);

/// The version a store witness names. Pure in-memory parsing with no disk I/O.
pub(crate) fn version_of(witness: &str) -> Option<Version> {
    let (size, modified) = witness::size_and_mtime(witness)?;
    Some((size, modified as f64 / 1e6))
}

/// Checks in memory whether an already-captured store fact `opened_fact` matches a previously
/// recorded file identity (`source_size`, `source_modified_at_ms`, and optional `source_witness`).
pub(crate) fn same_source_fact(
    path: &Path,
    source_size: Option<u64>,
    source_modified_at_ms: Option<f64>,
    source_witness: Option<&str>,
    opened_fact: &str,
) -> bool {
    let Some((now_size, now_modified)) = version_of(opened_fact) else {
        return false;
    };
    let expected = match (source_size, source_modified_at_ms) {
        (Some(size), Some(modified)) => Some((size, modified)),
        _ => source_witness.and_then(version_of),
    };
    let Some((expected_size, expected_modified)) = expected else {
        return false;
    };
    // The predecessor cuts the time of a DjVu to whole milliseconds.
    let cut = crate::djvu::is_djvu(path) && expected_modified == now_modified.trunc();
    if expected_size != now_size || !(expected_modified == now_modified || cut) {
        return false;
    }
    // Another file id: another file was put here, or another disk is mounted here. A device number
    // may change when its drive is attached again, so that alone says nothing.
    let id = |fact: &str| witness::file_id(fact).map(|(_, id)| id);
    if let Some(left) = source_witness
        && id(left) != id(opened_fact)
    {
        return false;
    }
    true
}

fn version(path: &Path) -> Option<Version> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_nanos() as f64 / 1e6))
}

fn read(path: &Path) -> io::Result<Value> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err(fsio::invalid("invalid recent file list"));
    }
    bounded_json::from_slice::<Value>(&fs::read(path)?)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| fsio::invalid("unsupported recent file list"))
}

fn decode_entries(data: &Value) -> Vec<Entry> {
    data["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| serde_json::from_value::<Entry>(file.clone()).ok())
        .filter(|entry| Path::new(&entry.original_path).is_absolute())
        .collect()
}

/// One of the two lists, or none when there is no file, and whether a save may write that file. A damaged
/// one counts as missing once it is moved aside, which only `set_aside` allows; any other one that cannot be
/// read stays, and nothing is saved over it (W09/W10).
fn read_list(path: &Path, set_aside: bool) -> (Option<Value>, bool) {
    let error = match crate::store::replace::read_recovered(path, || read(path)) {
        Ok(list) => return (list, true),
        Err(error) => error,
    };
    stderr_line!("evb-viewer-next: cannot read recent files list: {error}");
    // Only the content can be damaged. An error of the system, whatever its kind, says nothing about it.
    let aside = set_aside
        && error.raw_os_error().is_none()
        && error.kind() == io::ErrorKind::InvalidInput
        && crate::shell::settings::quarantine_corrupt_file(path)
            .inspect_err(|error| stderr_line!("evb-viewer-next: cannot set it aside: {error}"))
            .is_ok();
    (None, aside)
}

/// Whether `entries`, read from the shared list, go on from the ones `older` was written with. Every open
/// has its own time, so an entry of that time is still there unless the list was cleared since, in Electron.
/// Ten later opens look the same, and then the older entries go too: a cleared history never comes back.
/// The first builds with this file wrote paths in place of times. The next save writes the times.
fn continues(entries: &[Entry], older: &Value) -> bool {
    let kept = |mark: &Value| {
        entries
            .iter()
            .any(|entry| *mark == entry.timestamp || *mark == entry.original_path)
    };
    let listed = |field: &str| older[field].as_array().into_iter().flatten();
    listed("after").any(kept) || listed("files").any(|file| kept(&file["timestamp"]))
}

fn remove_list(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if !fsio::is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Whether the older list of `profile` is absent or can be read.
pub(crate) fn reads_older(profile: &Path) -> bool {
    read(&profile.join(OLDER_FILE)).map_or_else(|error| fsio::is_missing(&error), |_| true)
}

/// Adds the files in the lists of `from` to those of `profile`, each at its place in time, and the
/// reading positions that `profile` lacks. `None` when either list cannot be read.
pub(crate) fn merge(from: &Path, profile: &Path) -> io::Result<Option<bool>> {
    let (source, mut recent) = (
        Recent::load(Some(from), false)?,
        Recent::load(Some(profile), false)?,
    );
    if !source.writable || !recent.writable {
        return Ok(None);
    }
    let before = recent.entries.clone();
    for entry in source.entries {
        let known = recent
            .entries
            .iter_mut()
            .find(|known| known.original_path == entry.original_path);
        if let Some(known) = known {
            if known.reading_view.is_none() {
                known.reading_view = entry.reading_view;
            }
            continue;
        }
        recent.insert_in_time(entry);
    }
    recent.entries.truncate(RETAIN_LIMIT);
    if recent.entries == before {
        return Ok(Some(false));
    }
    recent.save()?;
    Ok(Some(true))
}

pub struct Recent {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
    /// The file's other fields, kept as they were.
    data: Value,
    /// What `recentFiles.older.json` holds.
    older: Vec<Entry>,
    /// False when the existing file could not be read (other than missing), so a later open does
    /// not overwrite the user's history with a fresh single-item list (W09/W10).
    writable: bool,
    /// What the last `remove_gone` took out, for one Undo.
    removed: Vec<Entry>,
}

impl Recent {
    /// Bad entries are left out one by one, as Electron does. In an installed profile a damaged list
    /// is moved aside, as Electron does, and the older entries stay.
    /// Any other error than a missing file keeps the store read-only so the next open never
    /// overwrites the existing history (W09/W10).
    pub fn load(profile: Option<&Path>, installed: bool) -> io::Result<Self> {
        let mut recent = Self {
            path: profile.map(|dir| dir.join(FILE)),
            entries: Vec::new(),
            data: serde_json::json!({"version": 1, "files": []}),
            older: Vec::new(),
            writable: true,
            removed: Vec::new(),
        };
        let Some(path) = recent.path.clone() else {
            return Ok(recent);
        };
        let (list, writable) = read_list(&path, installed);
        recent.writable = writable;
        if !writable {
            return Ok(recent);
        }
        // Both apps clear the list by writing an empty one, so a missing one was not cleared.
        let missing = list.is_none();
        if let Some(list) = list {
            recent.entries = decode_entries(&list);
            recent.data = list;
        }
        let older_path = path.with_file_name(OLDER_FILE);
        // Electron does not know this file, so a damaged one is moved aside in every profile.
        let (older, writable) = read_list(&older_path, true);
        recent.writable = writable;
        let Some(older) = older else {
            return Ok(recent);
        };
        if !missing && !continues(&recent.entries, &older) {
            if let Err(error) = remove_list(&older_path) {
                stderr_line!("evb-viewer-next: cannot remove cleared recent files: {error}");
            }
            return Ok(recent);
        }
        recent.older = decode_entries(&older);
        for entry in &recent.older {
            if recent.entries.len() < RETAIN_LIMIT
                && !recent
                    .entries
                    .iter()
                    .any(|known| known.original_path == entry.original_path)
            {
                recent.entries.push(entry.clone());
            }
        }
        // Electron starts an empty list when it finds none, which would read as cleared.
        if missing && let Err(error) = recent.save() {
            stderr_line!("evb-viewer-next: cannot restore recent files list: {error}");
        }
        Ok(recent)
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
        let keep_verified = self
            .entries
            .iter()
            .find(|entry| entry.original_path == path)
            .is_some_and(|entry| entry.view_verified);
        self.mark_probe(path, availability, keep_verified)
    }

    pub(super) fn mark_probe(
        &mut self,
        path: &str,
        availability: Availability,
        view_verified: bool,
    ) -> bool {
        let verified = availability == Availability::Present && view_verified;
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.original_path == path)
            && (entry.availability != availability || entry.view_verified != verified)
        {
            entry.availability = availability;
            entry.view_verified = verified;
            return true;
        }
        false
    }

    pub(super) fn removed_paths(&self) -> Vec<PathBuf> {
        self.removed
            .iter()
            .map(|entry| PathBuf::from(&entry.original_path))
            .collect()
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

    fn insert_in_time(&mut self, entry: Entry) {
        let place = self
            .entries
            .iter()
            .position(|other| other.timestamp < entry.timestamp)
            .unwrap_or(self.entries.len());
        self.entries.insert(place, entry);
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
            self.insert_in_time(entry.clone());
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
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let (shared, older) = self.entries.split_at(self.entries.len().min(SHARED_LIMIT));
        let (shared, older) = (shared.to_vec(), older.to_vec());
        let holds = |list: &[Entry], entry: &Entry| {
            list.iter()
                .any(|other| other.original_path == entry.original_path)
        };
        // Each entry is written where it goes before it leaves where it was, so a crash or a full disk
        // between two writes leaves it in both files, never in neither.
        let leaves_shared = older.iter().any(|entry| !holds(&self.older, entry));
        let mut both: Vec<_> = self.older.clone();
        both.retain(|entry| holds(&shared, entry));
        let leaves_older = !both.is_empty();
        if leaves_shared {
            both.extend_from_slice(&older);
            self.write_older(&path, &shared, both)?;
        }
        self.data["version"] = self.data["version"].as_u64().unwrap_or(1).into();
        self.data["files"] = serde_json::to_value(&shared)?;
        fsio::write_atomic(&path, &serde_json::to_vec_pretty(&self.data)?)?;
        if leaves_older || !leaves_shared {
            self.write_older(&path, &shared, older)?;
        }
        Ok(())
    }

    /// Writes the entries Electron never sees, with the times of the ones that stand before them.
    fn write_older(&mut self, path: &Path, shared: &[Entry], older: Vec<Entry>) -> io::Result<()> {
        let path = path.with_file_name(OLDER_FILE);
        if older.is_empty() {
            remove_list(&path)?;
        } else {
            let after: Vec<_> = shared.iter().map(|entry| entry.timestamp).collect();
            let list = serde_json::json!({"version": 1, "after": after, "files": &older});
            fsio::write_atomic(&path, &serde_json::to_vec_pretty(&list)?)?;
        }
        self.older = older;
        Ok(())
    }

    /// An open moves the file to the front, keeping its stored view only when the file's
    /// byte identity still matches (`addRecentFile`).
    pub fn opened(&mut self, path: &Path) -> io::Result<bool> {
        if !self.writable {
            return Err(io::Error::other(
                "recent files cannot be updated after a load error",
            ));
        }
        let Some((size, modified)) = version(path) else {
            return Ok(false);
        };
        let now_fact = witness::path_fact(path).ok().flatten();
        let original = path.to_string_lossy().into_owned();
        let saved_entries = self.entries.clone();
        let previous = self
            .entries
            .iter()
            .position(|entry| entry.original_path == original)
            .map(|index| self.entries.remove(index));
        let reading_view = previous
            .as_ref()
            .and_then(|entry| entry.reading_view.as_ref())
            .filter(|stored| {
                now_fact.as_deref().is_some_and(|fact| {
                    same_source_fact(
                        path,
                        Some(stored.source_size),
                        Some(stored.source_modified_at_ms),
                        stored.source_witness.as_deref(),
                        fact,
                    )
                })
            })
            .cloned();
        let view_verified = reading_view.is_some();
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
                reading_view,
                view_verified,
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
    /// `left` is the store witness of the version the reader saw: a position in bytes another
    /// program has replaced since says nothing about the file now.
    pub fn remember(&mut self, path: &Path, left: &str, view: ReadingView) -> io::Result<bool> {
        let original = path.to_string_lossy();
        let Some(version) = version_of(left) else {
            return Ok(false);
        };
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.original_path == original)
        else {
            return Ok(false);
        };
        let now = witness::path_fact(path).ok().flatten();
        let stored = if witness::same(now.as_deref(), Some(left)) {
            Some(StoredView {
                source_witness: now,
                ..StoredView::new(view, version)
            })
        } else if now.as_deref().and_then(version_of) == Some(version)
            && entry
                .reading_view
                .as_ref()
                .is_some_and(|stored| stored.source_witness.is_none())
        {
            // Another file with the same size and time, which `view` cannot tell from the one an
            // entry without a witness was left on.
            None
        } else {
            return Ok(false);
        };
        let verified = stored.is_some();
        if entry.reading_view == stored && entry.view_verified == verified {
            return Ok(false);
        }
        let disk_changed = entry.reading_view != stored;
        entry.reading_view = stored;
        entry.view_verified = verified;
        if verified {
            entry.file_size = version.0;
            entry.modified_at = Some(version.1 as i64);
        }
        if disk_changed {
            self.save().map(|()| true)
        } else {
            Ok(true)
        }
    }

    /// The view a reader left `path` at, when an already-captured file fact matches.
    /// Pure in-memory comparison with zero disk I/O.
    pub fn view_for(entries: &[Entry], path: &Path, opened_fact: &str) -> Option<ReadingView> {
        let original = path.to_string_lossy();
        let stored = entries
            .iter()
            .find(|entry| entry.original_path == original)?
            .reading_view
            .as_ref()?;
        if !same_source_fact(
            path,
            Some(stored.source_size),
            Some(stored.source_modified_at_ms),
            stored.source_witness.as_deref(),
            opened_fact,
        ) {
            return None;
        }
        Some(ReadingView {
            anchor: stored.beside_page.or(stored.view.anchor),
            ..stored.view.clone()
        })
    }

    /// The view a reader left `path` at, when its bytes are the ones it was left on.
    pub fn view(entries: &[Entry], path: &Path) -> Option<ReadingView> {
        let fact = witness::path_fact(path).ok().flatten()?;
        Self::view_for(entries, path, &fact)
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

/// Checks whether `path` can be opened for Last-Session reopen:
/// - `Present`: opened for reading and confirmed a regular file
/// - `Gone`: missing on a mounted volume (confirmed deleted)
/// - `Unreachable`: unmounted volume, permission/I/O error, or non-file (kept in offer)
pub(crate) fn reopen_availability(path: &Path) -> Availability {
    match fs::File::open(path) {
        Ok(file) => {
            if file.metadata().is_ok_and(|meta| meta.is_file()) {
                Availability::Present
            } else {
                Availability::Unreachable
            }
        }
        Err(error)
            if fsio::is_missing(&error)
                && volume_mounted(path)
                && !path.starts_with("/run/user") =>
        {
            Availability::Gone
        }
        Err(_) => Availability::Unreachable,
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

    fn left(path: &Path) -> String {
        witness::path_fact(path).unwrap().unwrap()
    }

    #[test]
    fn a_position_is_not_written_onto_another_file_of_the_same_size_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("book.pdf");
        fs::write(&file, "first book").unwrap();
        let time = fs::metadata(&file).unwrap().modified().unwrap();
        let mut recent = Recent::load(Some(dir.path()), true).unwrap();
        recent.opened(&file).unwrap();
        let opened = left(&file);
        assert!(recent.remember(&file, &opened, view(3)).unwrap());

        let other = dir.path().join("other.pdf");
        fs::write(&other, "other book").unwrap();
        fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(time)
            .unwrap();
        fs::rename(&other, &file).unwrap();
        assert_eq!(version(&file), version_of(&opened));

        // The earlier position is not the new file's, before the old view closes and after.
        assert!(Recent::view(recent.entries(), &file).is_none());
        recent.remember(&file, &opened, view(9)).unwrap();
        assert!(Recent::view(recent.entries(), &file).is_none());
        let reloaded = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(reloaded.entries().len(), 1);
        assert!(Recent::view(reloaded.entries(), &file).is_none());

        // A reader of the new file is remembered, and the old view closing late takes nothing away.
        assert!(recent.remember(&file, &left(&file), view(5)).unwrap());
        assert!(!recent.remember(&file, &opened, view(9)).unwrap());
        let reloaded = Recent::load(Some(dir.path()), true).unwrap();
        for recent in [&recent, &reloaded] {
            assert_eq!(
                Recent::view(recent.entries(), &file).unwrap().current_page,
                5
            );
        }
    }

    #[test]
    fn a_position_does_not_pass_to_a_file_of_the_same_size_and_time_on_another_disk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("book.pdf");
        fs::write(&file, "first book").unwrap();
        let mut recent = Recent::load(Some(dir.path()), true).unwrap();
        recent.opened(&file).unwrap();
        let opened = left(&file);
        recent.remember(&file, &opened, view(3)).unwrap();
        let (device, id) = witness::file_id(&opened).unwrap();
        let head = opened.strip_suffix(&format!(":{device}:{id}")).unwrap();
        // The device and file id the position was left on, and whether it is still this file's.
        for (device, id, kept) in [
            (device, id, true),
            (device + 1, id, true),
            (device, id + 1, false),
            (device + 1, id + 1, false),
            (device + 1, 0, false),
        ] {
            let stored = recent.entries[0].reading_view.as_mut().unwrap();
            stored.source_witness = Some(format!("{head}:{device}:{id}"));
            assert_eq!(
                Recent::view(recent.entries(), &file).is_some(),
                kept,
                "{device}:{id}"
            );
        }
    }

    /// Electron and older versions store no witness: size and time decide, as they did.
    #[test]
    fn a_position_without_a_witness_goes_by_size_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("book.pdf");
        fs::write(&file, "first book").unwrap();
        let mut recent = Recent::load(Some(dir.path()), true).unwrap();
        recent.opened(&file).unwrap();
        let opened = left(&file);
        recent.remember(&file, &opened, view(3)).unwrap();
        let list = dir.path().join(FILE);
        let mut stored: Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
        fn strip(value: &mut Value) -> usize {
            match value {
                Value::Object(map) => {
                    let own = usize::from(map.remove("sourceWitness").is_some());
                    own + map.values_mut().map(strip).sum::<usize>()
                }
                Value::Array(items) => items.iter_mut().map(strip).sum(),
                _ => 0,
            }
        }
        assert_eq!(strip(&mut stored), 1);
        fs::write(&list, stored.to_string()).unwrap();
        let mut recent = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(
            Recent::view(recent.entries(), &file).unwrap().current_page,
            3
        );
        // Told of another file there, it is dropped, as it may be about either.
        let (rest, _) = opened.rsplit_once(':').unwrap();
        assert!(
            recent
                .remember(&file, &format!("{rest}:1"), view(9))
                .unwrap()
        );
        assert!(Recent::view(recent.entries(), &file).is_none());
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
        assert!(recent.remember(&second, &left(&second), view(7)).unwrap());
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
    fn opens_move_to_the_front_and_a_view_belongs_to_its_bytes() {
        let dir = crate::store::testing::scratch("recent-files");
        fs::write(
            dir.join(FILE),
            br#"{"version":1,"other":{"kept":true},"files":[{"originalPath":"relative.pdf","fileName":"x","timestamp":1,"fileSize":1},7]}"#,
        )
        .unwrap();
        let mut recent = Recent::load(Some(&dir), true).unwrap();
        assert!(recent.entries().is_empty() && !recent.load_failed());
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
                .remember(&files[0], &left(&files[0]), view(3))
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
                .remember(&files[5], &left(&files[5]), view(17))
                .unwrap()
        );
        assert!(
            !recent
                .remember(&files[5], &left(&files[5]), view(17))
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

    /// Electron keeps ten entries: what this app remembers beyond them never stands in its file.
    #[test]
    fn electron_gets_ten_entries_and_cannot_lose_the_older_ones() {
        let dir = crate::store::testing::scratch("recent-older");
        let list = dir.join(FILE);
        let paths = |entries: &[Entry]| -> Vec<String> {
            entries.iter().map(|e| e.original_path.clone()).collect()
        };
        let shared = || -> Value { serde_json::from_slice(&fs::read(&list).unwrap()).unwrap() };
        // A list a version without the second file wrote.
        let files: Vec<Value> = (0..14)
            .map(|i| {
                serde_json::json!({"originalPath": dir.join(format!("old {i}.pdf")),
                    "fileName": format!("old {i}.pdf"), "timestamp": 100 - i, "fileSize": 1})
            })
            .collect();
        fs::write(
            &list,
            serde_json::to_vec(&serde_json::json!({"version": 1, "files": files})).unwrap(),
        )
        .unwrap();
        let book = dir.join("book.pdf");
        fs::write(&book, b"bytes").unwrap();
        let mut recent = Recent::load(Some(&dir), true).unwrap();
        recent.opened(&book).unwrap();
        assert_eq!(shared()["files"].as_array().unwrap().len(), SHARED_LIMIT);
        let reloaded = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(paths(reloaded.entries()), paths(recent.entries()));
        assert_eq!(reloaded.entries().len(), 15);

        // Electron opens an older one: it moves it to the front and drops its tenth.
        let mut data = shared();
        let entries = data["files"].as_array_mut().unwrap();
        entries.pop();
        entries.insert(0, files[12].clone());
        fs::write(&list, serde_json::to_vec(&data).unwrap()).unwrap();
        let back = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(back.entries().len(), 14);
        assert_eq!(back.entries()[0].file_name, "old 12.pdf");

        // Electron clears its history: the older entries do not come back.
        fs::write(&list, br#"{"version":1,"files":[]}"#).unwrap();
        assert!(Recent::load(Some(&dir), true).unwrap().entries().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    /// A list of `count` entries, "old 0.pdf" the newest, as this app leaves it in `dir`.
    fn stored(dir: &Path, count: i64) -> Recent {
        let files: Vec<Value> = (0..count)
            .map(|i| {
                serde_json::json!({"originalPath": dir.join(format!("old {i}.pdf")),
                    "fileName": format!("old {i}.pdf"), "timestamp": 1000 - i, "fileSize": 1})
            })
            .collect();
        let list = serde_json::json!({"version": 1, "files": files});
        remove_list(&dir.join(OLDER_FILE)).unwrap();
        fs::write(dir.join(FILE), list.to_string()).unwrap();
        let mut recent = Recent::load(Some(dir), true).unwrap();
        recent.save().unwrap();
        recent
    }

    fn names(recent: &Recent) -> Vec<&str> {
        let entries = recent.entries().iter();
        entries.map(|entry| entry.file_name.as_str()).collect()
    }

    #[test]
    fn a_history_cleared_in_electron_stays_cleared_when_one_of_its_files_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let recent = stored(dir.path(), 14);
        assert!(dir.path().join(OLDER_FILE).exists());
        // Electron clears, then opens the third file again: the same path, opened now.
        let mut again = serde_json::to_value(&recent.entries()[2]).unwrap();
        again["timestamp"] = now_ms().into();
        let list = serde_json::json!({"version": 1, "files": [again]});
        fs::write(dir.path().join(FILE), list.to_string()).unwrap();
        for _ in 0..2 {
            let back = Recent::load(Some(dir.path()), true).unwrap();
            assert_eq!(names(&back), ["old 2.pdf"]);
        }
        assert!(!dir.path().join(OLDER_FILE).exists());
    }

    /// The body of `Recent::save` at 0d64dd46a6, whose builds wrote paths in `after`.
    fn save_with_paths(path: &Path, data: &mut Value, entries: &[Entry]) {
        data["version"] = data["version"].as_u64().unwrap_or(1).into();
        let (shared, older) = entries.split_at(entries.len().min(SHARED_LIMIT));
        data["files"] = serde_json::to_value(shared).unwrap();
        let older_path = path.with_file_name(OLDER_FILE);
        let after: Vec<_> = shared.iter().map(|entry| &entry.original_path).collect();
        let list = serde_json::json!({"version": 1, "after": after, "files": older});
        fsio::write_atomic(&older_path, &serde_json::to_vec_pretty(&list).unwrap()).unwrap();
        fsio::write_atomic(path, &serde_json::to_vec_pretty(data).unwrap()).unwrap();
    }

    #[test]
    fn the_older_entries_a_build_wrote_after_paths_are_carried_over() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join(FILE);
        let older = dir.path().join(OLDER_FILE);
        let mut recent = stored(dir.path(), 60);
        let expected: Vec<_> = (0..60).map(|i| format!("old {i}.pdf")).collect();
        save_with_paths(&list, &mut recent.data, &recent.entries);
        let written: Value = serde_json::from_slice(&fs::read(&older).unwrap()).unwrap();
        assert!(written["after"][0].is_string());
        let mut back = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(names(&back), expected);
        back.save().unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&older).unwrap()).unwrap();
        assert!(written["after"][0].is_i64());
        let back = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(names(&back), expected);
        // A history cleared since stays cleared.
        save_with_paths(&list, &mut recent.data, &recent.entries);
        fs::write(&list, br#"{"version":1,"files":[]}"#).unwrap();
        let back = Recent::load(Some(dir.path()), true).unwrap();
        assert!(back.entries().is_empty());
        assert!(!older.exists());
    }

    #[test]
    fn removing_files_in_electron_keeps_the_older_entries() {
        let dir = tempfile::tempdir().unwrap();
        stored(dir.path(), 14);
        let list = dir.path().join(FILE);
        let mut data: Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
        data["files"].as_array_mut().unwrap().drain(..9);
        fs::write(&list, data.to_string()).unwrap();
        let back = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(
            names(&back),
            [
                "old 9.pdf",
                "old 10.pdf",
                "old 11.pdf",
                "old 12.pdf",
                "old 13.pdf"
            ]
        );
    }

    #[test]
    fn a_damaged_list_leaves_the_older_entries() {
        let dir = tempfile::tempdir().unwrap();
        stored(dir.path(), 12);
        fs::write(dir.path().join(FILE), b"{ broken json").unwrap();
        let blocked = Recent::load(Some(dir.path()), false).unwrap();
        assert!(blocked.load_failed());
        assert!(dir.path().join(OLDER_FILE).exists());
        for _ in 0..2 {
            let back = Recent::load(Some(dir.path()), true).unwrap();
            assert!(!back.load_failed());
            assert_eq!(names(&back), ["old 10.pdf", "old 11.pdf"]);
        }
    }

    #[test]
    fn a_damaged_older_list_is_set_aside_and_the_shared_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        stored(dir.path(), 12);
        fs::write(dir.path().join(OLDER_FILE), b"{ broken json").unwrap();
        let back = Recent::load(Some(dir.path()), false).unwrap();
        assert!(!back.load_failed());
        assert_eq!(back.entries().len(), SHARED_LIMIT);
        assert!(fs::read_dir(dir.path()).unwrap().any(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.starts_with(OLDER_FILE) && name.ends_with(".corrupt")
        }));
    }

    /// The disk takes no new version of one of the two files, as when it fills up or the app dies there.
    #[test]
    fn a_save_that_stops_between_its_files_loses_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let reopened = dir.path().join("old 10.pdf");
        fs::write(&reopened, b"bytes").unwrap();
        let removed = dir.path().join("old 3.pdf");
        type Change = fn(&mut Recent, &Path) -> io::Result<bool>;
        for (count, change, path) in [
            (11, Recent::remove as Change, &removed),
            (12, Recent::remove as Change, &removed),
            (11, Recent::opened as Change, &reopened),
            (14, Recent::opened as Change, &reopened),
        ] {
            for blocked in [FILE, OLDER_FILE] {
                let mut recent = stored(dir.path(), count);
                // A folder in its place: neither replaced by a file nor removed as one.
                let file = dir.path().join(blocked);
                let away = dir.path().join("away.json");
                fs::rename(&file, &away).unwrap();
                fs::create_dir(&file).unwrap();
                fs::write(file.join("inside"), b"").unwrap();
                assert!(change(&mut recent, path).is_err());
                fs::remove_dir_all(&file).unwrap();
                fs::rename(&away, &file).unwrap();
                let back = Recent::load(Some(dir.path()), true).unwrap();
                let back = names(&back);
                for i in (0..count).filter(|i| *i != 3) {
                    assert!(
                        back.contains(&format!("old {i}.pdf").as_str()),
                        "{count} {blocked}: lost {i} of {back:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_cut_while_an_older_file_is_opened_keeps_every_entry_and_its_position() {
        for index in SHARED_LIMIT..20 {
            for blocked in [FILE, OLDER_FILE] {
                let dir = tempfile::tempdir().unwrap();
                let name = format!("old {index}.pdf");
                let book = dir.path().join(&name);
                fs::write(&book, b"bytes").unwrap();
                let mut recent = stored(dir.path(), 20);
                assert!(recent.remember(&book, &left(&book), view(index)).unwrap());
                let file = dir.path().join(blocked);
                let away = dir.path().join("away.json");
                fs::rename(&file, &away).unwrap();
                fs::create_dir(&file).unwrap();
                fs::write(file.join("inside"), b"").unwrap();
                assert!(recent.opened(&book).is_err());
                fs::remove_dir_all(&file).unwrap();
                fs::rename(&away, &file).unwrap();
                let mut back = Recent::load(Some(dir.path()), true).unwrap();
                for opened in [false, true] {
                    if opened {
                        back.opened(&book).unwrap();
                        assert_eq!(names(&back)[0], name);
                        back = Recent::load(Some(dir.path()), true).unwrap();
                    }
                    assert_eq!(back.entries().len(), 20, "{index} {blocked}");
                    let left = Recent::view(back.entries(), &book).unwrap();
                    assert_eq!(left.current_page, index, "{index} {blocked}");
                }
            }
        }
    }

    #[test]
    fn an_older_list_that_cannot_be_read_is_never_replaced_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        stored(dir.path(), 14);
        let older = dir.path().join(OLDER_FILE);
        let shared = dir.path().join(FILE);
        let before = [fs::read(&older).unwrap(), fs::read(&shared).unwrap()];
        let book = dir.path().join("book.pdf");
        fs::write(&book, b"bytes").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&older, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read(&older).is_ok() {
                return; // Root reads it all the same.
            }
        }
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            let mut options = fs::OpenOptions::new();
            options.read(true).share_mode(0).open(&older).unwrap()
        };
        let mut blocked = Recent::load(Some(dir.path()), true).unwrap();
        assert!(blocked.load_failed());
        assert!(blocked.opened(&book).is_err());
        assert!(blocked.clear().is_err());
        assert!(blocked.reload().is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&older, fs::Permissions::from_mode(0o644)).unwrap();
        }
        #[cfg(windows)]
        drop(held);
        assert_eq!(
            [fs::read(&older).unwrap(), fs::read(&shared).unwrap()],
            before
        );
        blocked.reload().unwrap();
        assert_eq!(blocked.entries().len(), 14);
        assert!(blocked.opened(&book).unwrap());
        let back = Recent::load(Some(dir.path()), true).unwrap();
        assert_eq!(back.entries().len(), 15);
    }

    #[test]
    fn a_damaged_list_of_an_installed_profile_is_set_aside() {
        let dir = crate::store::testing::scratch("recent-aside");
        let book = dir.join("book.pdf");
        fs::write(&book, b"bytes").unwrap();
        fs::write(dir.join(FILE), b"{ broken json").unwrap();
        let mut recent = Recent::load(Some(&dir), true).unwrap();
        assert!(!recent.load_failed());
        recent.opened(&book).unwrap();
        let aside = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == "corrupt"))
            .unwrap();
        assert_eq!(fs::read(aside).unwrap(), b"{ broken json");
        fs::remove_dir_all(dir).unwrap();
    }

    /// `STORED_RECENT_READING_VIEW_SCHEMA` takes fractions from 0 to 1 only.
    #[test]
    fn a_position_beside_the_page_stays_readable_in_electron() {
        let dir = crate::store::testing::scratch("recent-beside");
        let book = dir.join("book.pdf");
        fs::write(&book, b"bytes").unwrap();
        let mut beside = view(3);
        beside.anchor.as_mut().unwrap().page_x_fraction = -0.25;
        beside.anchor.as_mut().unwrap().page_y_fraction = 1.125;
        let mut recent = Recent::load(Some(&dir), true).unwrap();
        recent.opened(&book).unwrap();
        recent
            .remember(&book, &left(&book), beside.clone())
            .unwrap();
        let data: Value = serde_json::from_slice(&fs::read(dir.join(FILE)).unwrap()).unwrap();
        let anchor = &data["files"][0]["readingView"]["anchor"];
        assert_eq!(anchor["pageXFraction"], 0.);
        assert_eq!(anchor["pageYFraction"], 1.);
        let recent = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(Recent::view(recent.entries(), &book), Some(beside));
        fs::remove_dir_all(dir).unwrap();
    }

    /// The predecessor writes `Math.trunc(stat.mtimeMs)` for a DjVu and `stat.mtimeMs` for a PDF.
    #[test]
    fn the_whole_milliseconds_of_the_predecessor_count_for_a_djvu_only() {
        let dir = crate::store::testing::scratch("recent-djvu-time");
        for (name, comes_back) in [("book.djvu", true), ("book.pdf", false)] {
            let book = dir.join(name);
            std::fs::write(&book, b"content").unwrap();
            let at = UNIX_EPOCH + std::time::Duration::from_micros(1_780_000_000_123_400);
            fs::File::options()
                .write(true)
                .open(&book)
                .unwrap()
                .set_modified(at)
                .unwrap();
            let mut recent = Recent::load(Some(&dir), false).unwrap();
            recent.opened(&book).unwrap();
            assert!(recent.remember(&book, &left(&book), view(1)).unwrap());
            let mut entries = recent.entries().to_vec();
            let entry = entries
                .iter_mut()
                .find(|entry| Path::new(&entry.original_path) == book)
                .unwrap();
            let stored = entry.reading_view.as_mut().unwrap();
            stored.source_modified_at_ms = 1_780_000_000_123.;
            assert_eq!(
                Recent::view(&entries, &book).is_some(),
                comes_back,
                "{name}"
            );
            let entry = entries
                .iter_mut()
                .find(|entry| Path::new(&entry.original_path) == book)
                .unwrap();
            let stored = entry.reading_view.as_mut().unwrap();
            stored.source_modified_at_ms = 1_780_000_000_122.;
            assert!(Recent::view(&entries, &book).is_none(), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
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

    /// The list 0.1.637 wrote for three books, moved to `dir`, with `odd` in place of the second entry's fields.
    fn stable_list(dir: &Path, odd: &Value) -> Vec<String> {
        let mut data: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/stable-0.1.637/recentFiles.json.fixture"
        ))
        .unwrap();
        let files = data["files"].as_array_mut().unwrap();
        for file in files.iter_mut() {
            let path = dir.join(file["fileName"].as_str().unwrap());
            file["originalPath"] = path.to_str().unwrap().into();
        }
        for (key, value) in odd.as_object().unwrap() {
            files[1][key] = value.clone();
        }
        let names = files.iter().map(|file| file["fileName"].as_str().unwrap());
        let names = names.map(str::to_owned).collect();
        fs::write(dir.join(FILE), serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        names
    }

    fn file_names(recent: &Recent) -> Vec<String> {
        let names = recent.entries().iter().map(|entry| entry.file_name.clone());
        names.collect()
    }

    /// `v.fallback(v.optional(STORED_RECENT_READING_VIEW_SCHEMA), undefined)` in `electron/recentFiles.ts`.
    #[test]
    fn an_unusable_position_costs_a_stable_entry_its_position_only() {
        let dir = crate::store::testing::scratch("recent-odd-view");
        let new = dir.join("new.pdf");
        fs::write(&new, b"bytes").unwrap();
        let listed = stable_list(&dir, &serde_json::json!({}));
        let good = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(file_names(&good), listed);
        assert!(good.entries().iter().all(|e| e.reading_view.is_some()));
        let sound = serde_json::to_value(good.entries()[1].reading_view.as_ref()).unwrap();
        let with = |key: &str, value: Value| {
            let mut view = sound.clone();
            view[key] = value;
            view
        };
        let mut past = sound["anchor"].clone();
        past["page"] = 81.into();
        for odd in [
            Value::Null,
            "text".into(),
            serde_json::json!({}),
            with("currentPage", 0.into()),
            with("currentPage", 81.into()),
            with("pageCount", Value::Null),
            with("zoom", (-1).into()),
            with("zoomMode", 7.into()),
            with("viewRotation", 45.into()),
            with("anchor", serde_json::json!({"page": 12})),
            with("anchor", past),
            with("sourceSize", "9".into()),
        ] {
            let listed = stable_list(&dir, &serde_json::json!({"readingView": odd}));
            let mut recent = Recent::load(Some(&dir), true).unwrap();
            assert_eq!(file_names(&recent), listed, "{odd}");
            let kept = recent.entries().iter().map(|e| e.reading_view.is_some());
            assert_eq!(kept.collect::<Vec<_>>(), [true, false, true], "{odd}");
            // The next open writes the list anew.
            assert!(recent.opened(&new).unwrap());
            let mut listed = listed;
            listed.insert(0, "new.pdf".into());
            assert_eq!(file_names(&Recent::load(Some(&dir), true).unwrap()), listed);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// Page Up to the end of a tall page leaves `affinity: "end"` in 0.1.637 (`pdfNavigationRequestResolver.ts`).
    #[test]
    fn the_end_of_a_page_is_a_position_of_a_stable_entry() {
        let dir = crate::store::testing::scratch("recent-end");
        let end = serde_json::json!({"page": 12, "pageXFraction": 0.5, "pageYFraction": 1,
            "viewportXFraction": 0.5, "viewportYFraction": 1, "affinity": "end"});
        stable_list(&dir, &serde_json::json!({}));
        let mut view = serde_json::to_value(
            &Recent::load(Some(&dir), true).unwrap().entries()[1].reading_view,
        )
        .unwrap();
        view["anchor"] = end;
        let listed = stable_list(&dir, &serde_json::json!({"readingView": view}));
        let recent = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(file_names(&recent), listed);
        let stored = serde_json::to_value(recent.entries()[1].reading_view.as_ref()).unwrap();
        assert_eq!(stored["anchor"]["affinity"], "end");
        assert_eq!(stored["anchor"]["pageYFraction"], 1.0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn odd_numbers_and_names_do_not_cost_a_stable_entry() {
        let dir = crate::store::testing::scratch("recent-odd-fields");
        for odd in [
            serde_json::json!({"fileSize": -1}),
            serde_json::json!({"fileSize": 1.5}),
            serde_json::json!({"timestamp": 1.0e12}),
            serde_json::json!({"modifiedAt": 1.5}),
            serde_json::json!({"modifiedAt": "today"}),
        ] {
            let listed = stable_list(&dir, &odd);
            let recent = Recent::load(Some(&dir), true).unwrap();
            assert_eq!(file_names(&recent), listed, "{odd}");
        }
        // Windows allows half of a surrogate pair in a file name, and Electron writes it as it is.
        stable_list(&dir, &serde_json::json!({}));
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        fs::write(
            dir.join(FILE),
            text.replace("second.pdf", r"half \ud83d.pdf"),
        )
        .unwrap();
        let recent = Recent::load(Some(&dir), true).unwrap();
        assert!(!recent.load_failed());
        assert_eq!(
            file_names(&recent),
            ["third.pdf", "half \u{fffd}.pdf", "first.pdf"]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// Windows allows half of a surrogate pair in a file name. Such an entry is not the file that has U+FFFD there.
    #[test]
    fn half_a_character_in_a_path_does_not_name_its_neighbour() {
        let dir = crate::store::testing::scratch("recent-half-path");
        let neighbour = dir.join("half \u{fffd}.pdf");
        fs::write(&neighbour, b"bytes").unwrap();
        stable_list(&dir, &serde_json::json!({}));
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        let text = text.replace("second.pdf", r"half \ud83d.pdf");
        fs::write(dir.join(FILE), text).unwrap();
        let half = |recent: &Recent| {
            let mut entries = recent.entries().iter();
            entries
                .find(|e| e.file_name == "half \u{fffd}.pdf")
                .cloned()
        };
        let mut recent = Recent::load(Some(&dir), true).unwrap();
        let stored = half(&recent).unwrap();
        // It is not listed as gone, which "Remove unavailable" takes off the list.
        let found = availability(Path::new(&stored.original_path));
        assert_eq!(found, Availability::Unreachable);
        assert!(!stored.location(recent.entries()).contains('\0'));

        assert!(recent.opened(&neighbour).unwrap());
        assert_eq!(recent.entries().len(), 4);
        assert!(recent.entries()[0].reading_view.is_none());
        assert!(recent.remove(&neighbour).unwrap());
        let recent = Recent::load(Some(&dir), true).unwrap();
        assert_eq!(half(&recent), Some(stored));
        assert_eq!(recent.entries().len(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cut_01637_replace_recovers_recent_list_and_refuses_unsettleable_journal() {
        // 1. No journal and no file -> empty list, writable.
        let empty = tempfile::tempdir().unwrap();
        let fresh = Recent::load(Some(empty.path()), true).unwrap();
        assert!(fresh.entries().is_empty());
        assert!(!fresh.load_failed());

        // 2. Cut 0.1.637 replace -> old recent list restored and journal gone.
        let recovered_dir = tempfile::tempdir().unwrap();
        let pdf = recovered_dir.path().join("recovered.pdf");
        fs::write(&pdf, b"%PDF-1.4\n").unwrap();
        let file = recovered_dir.path().join(FILE);
        let old = serde_json::json!({
            "version": 1,
            "files": [{
                "originalPath": pdf.to_string_lossy(),
                "fileName": "recovered.pdf",
                "timestamp": 123,
                "fileSize": 9,
            }]
        })
        .to_string();
        let staged = r#"{"version":1,"files":[]}"#;
        let (backup, journal) = crate::store::replace::write_cut_01637_replace(
            &file,
            old.as_bytes(),
            staged.as_bytes(),
        );
        assert!(!file.exists());
        let recent = Recent::load(Some(recovered_dir.path()), true).unwrap();
        assert!(!recent.load_failed());
        assert_eq!(file_names(&recent), ["recovered.pdf"]);
        assert_eq!(fs::read(&file).unwrap(), old.as_bytes());
        assert!(!journal.exists());
        assert!(!backup.exists());

        // 3. Unsettleable journals -> load_failed, writes refused, files untouched.
        for case in ["missing-backup", "tampered-backup", "malformed-journal"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(FILE);
            let (backup, journal) = crate::store::replace::write_cut_01637_replace(
                &file,
                old.as_bytes(),
                staged.as_bytes(),
            );
            match case {
                "missing-backup" => fs::remove_file(&backup).unwrap(),
                "tampered-backup" => fs::write(&backup, b"tampered").unwrap(),
                "malformed-journal" => fs::write(&journal, b"{broken").unwrap(),
                _ => unreachable!(),
            }
            let journal_before = fs::read(&journal).unwrap();
            let backup_before = fs::read(&backup).ok();
            let mut blocked = Recent::load(Some(dir.path()), true).unwrap();
            assert!(blocked.load_failed(), "{case}");
            assert!(blocked.entries().is_empty(), "{case}");
            assert!(blocked.opened(&pdf).is_err(), "{case}");
            assert!(!file.exists(), "{case}");
            assert_eq!(fs::read(&journal).unwrap(), journal_before, "{case}");
            assert_eq!(fs::read(&backup).ok(), backup_before, "{case}");
        }

        // 4. Non-missing recentFiles.json with stray journal -> read as-is, journal untouched.
        let present_dir = tempfile::tempdir().unwrap();
        let present_file = present_dir.path().join(FILE);
        let stray_journal = crate::store::replace::journal_path(&present_file);
        fs::write(&present_file, old.as_bytes()).unwrap();
        fs::write(&stray_journal, b"{stray").unwrap();
        let present = Recent::load(Some(present_dir.path()), true).unwrap();
        assert!(!present.load_failed());
        assert_eq!(file_names(&present), ["recovered.pdf"]);
        assert_eq!(fs::read(&stray_journal).unwrap(), b"{stray");
    }

    #[test]
    fn entry_reading_progress_filters_page_one_single_page_unknown_and_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let path = dir.path().join(name);
            fs::write(&path, b"pdf-bytes").unwrap();
            path
        };
        let unknown = make("unknown.pdf");
        let page_one = make("page-one.pdf");
        let single_page = make("single-page.pdf");
        let mid_book = make("mid-book.pdf");
        let unavailable = make("unavailable.pdf");

        let mut recent = Recent::load(Some(dir.path()), false).unwrap();
        for path in [&unknown, &page_one, &single_page, &mid_book, &unavailable] {
            recent.opened(path).unwrap();
        }
        let view = |page: usize, total: usize| ReadingView {
            current_page: page,
            page_count: total,
            zoom: 1.0,
            zoom_mode: "fit-width".into(),
            view_mode: "single".into(),
            continuous_scroll: true,
            view_rotation: 0,
            anchor: None,
        };
        let witness_of = |path: &Path| {
            crate::application::grant::Grant::acquire(path.to_path_buf())
                .unwrap()
                .fact()
        };
        assert!(
            recent
                .remember(&page_one, &witness_of(&page_one), view(1, 20))
                .unwrap()
        );
        assert!(
            recent
                .remember(&single_page, &witness_of(&single_page), view(1, 1))
                .unwrap()
        );
        assert!(
            recent
                .remember(&mid_book, &witness_of(&mid_book), view(42, 180))
                .unwrap()
        );
        assert!(
            recent
                .remember(&unavailable, &witness_of(&unavailable), view(12, 80))
                .unwrap()
        );
        recent.mark(&unavailable.to_string_lossy(), Availability::Gone);

        let progress_of = |path: &Path| {
            recent
                .entries()
                .iter()
                .find(|entry| Path::new(&entry.original_path) == path)
                .unwrap()
                .reading_progress()
        };
        assert_eq!(progress_of(&unknown), None);
        assert_eq!(progress_of(&page_one), None);
        assert_eq!(progress_of(&single_page), None);
        assert_eq!(progress_of(&mid_book), Some((42, 180)));
        assert_eq!(progress_of(&unavailable), None);
    }

    #[test]
    fn opened_clears_stale_reading_view_and_progress_requires_verified_matching_source() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.pdf");
        fs::write(&file, b"original-pdf-content-v1").unwrap();
        let old_fact = left(&file);

        let mut recent = Recent::load(Some(dir.path()), false).unwrap();
        recent.opened(&file).unwrap();
        assert!(recent.remember(&file, &old_fact, view(14)).unwrap());
        assert_eq!(
            recent.entries()[0].reading_progress(),
            Some((14, 80)),
            "in-memory remember verifies against live file"
        );

        // Fresh load from disk must NOT show unverified progress until verified against disk.
        let mut reloaded = Recent::load(Some(dir.path()), false).unwrap();
        assert_eq!(
            reloaded.entries()[0].reading_progress(),
            None,
            "loaded progress must stay hidden until verified against disk"
        );
        assert!(reloaded.entries()[0].matches_disk_reading_view());
        assert!(reloaded.mark_probe(&file.to_string_lossy(), Availability::Present, true));
        assert_eq!(reloaded.entries()[0].reading_progress(), Some((14, 80)));

        // Pure in-memory view_for compares against an already-captured fact without touching disk.
        let removed_copy = dir.path().join("ephemeral.pdf");
        fs::write(&removed_copy, b"ephemeral-bytes").unwrap();
        let ephemeral_fact = left(&removed_copy);
        recent.opened(&removed_copy).unwrap();
        assert!(
            recent
                .remember(&removed_copy, &ephemeral_fact, view(9))
                .unwrap()
        );
        fs::remove_file(&removed_copy).unwrap();
        assert_eq!(
            Recent::view_for(recent.entries(), &removed_copy, &ephemeral_fact)
                .map(|v| v.current_page),
            Some(9),
            "view_for must match purely in memory without statting disk"
        );

        // Replacing the file on disk invalidates disk verification and clears reading_view on open.
        fs::write(&file, b"shorter").unwrap();
        let new_fact = left(&file);
        assert_ne!(old_fact, new_fact);
        assert!(!reloaded.entries()[0].matches_disk_reading_view());
        assert!(reloaded.mark_probe(&file.to_string_lossy(), Availability::Present, false));
        assert_eq!(reloaded.entries()[0].reading_progress(), None);
        assert_eq!(Recent::view_for(reloaded.entries(), &file, &new_fact), None);

        reloaded.opened(&file).unwrap();
        assert_eq!(reloaded.entries()[0].reading_progress(), None);
        assert!(
            reloaded.entries()[0].reading_view.is_none(),
            "Recent::opened must clear stale reading_view when file identity changed"
        );
    }
}
