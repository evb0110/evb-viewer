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
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const LIMIT: usize = 10;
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredView {
    #[serde(flatten)]
    view: ReadingView,
    source_size: u64,
    source_modified_at_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub original_path: String,
    #[serde(default = "backend")]
    backend: String,
    pub file_name: String,
    timestamp: i64,
    file_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_view: Option<StoredView>,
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
fn version(path: &Path) -> Option<(u64, f64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_nanos() as f64 / 1e6))
}

pub struct Recent {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
    /// The file's other fields, kept as they were.
    data: Value,
}

impl Recent {
    /// Reads the list. Entries that do not decode are dropped one by one; an unreadable file reads empty.
    pub fn load(profile: Option<&Path>) -> Self {
        let path = profile.map(|dir| dir.join(FILE));
        let data: Value = path
            .as_deref()
            .and_then(|path| {
                let meta = fs::metadata(path).ok()?;
                (meta.len() <= MAX_BYTES).then(|| fs::read(path).ok())?
            })
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({"version": 1, "files": []}));
        let entries = data["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| serde_json::from_value::<Entry>(file.clone()).ok())
                    .filter(|entry| Path::new(&entry.original_path).is_absolute())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            path,
            entries,
            data,
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        self.data["version"] = self.data["version"].as_u64().unwrap_or(1).into();
        self.data["files"] = serde_json::to_value(&self.entries)?;
        fsio::write_atomic(path, &serde_json::to_vec_pretty(&self.data)?)
    }

    /// An open moves the file to the front, keeping its stored view (`addRecentFile`).
    pub fn opened(&mut self, path: &Path) -> io::Result<()> {
        let Some((size, modified)) = version(path) else {
            return Ok(());
        };
        let original = path.to_string_lossy().into_owned();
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
                backend: backend(),
                timestamp: now_ms(),
                file_size: size,
                modified_at: Some(modified as i64),
                reading_view: previous.and_then(|entry| entry.reading_view),
            },
        );
        self.entries.truncate(LIMIT);
        self.save()
    }

    /// Remembers where a reader left a file already in the list; never adds one.
    pub fn remember(&mut self, path: &Path, view: ReadingView) -> io::Result<bool> {
        let original = path.to_string_lossy();
        let Some((size, modified)) = version(path) else {
            return Ok(false);
        };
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
    pub fn view(&self, path: &Path) -> Option<ReadingView> {
        let original = path.to_string_lossy();
        let stored = self
            .entries
            .iter()
            .find(|entry| entry.original_path == original)?
            .reading_view
            .as_ref()?;
        let (size, modified) = version(path)?;
        (stored.source_size == size && stored.source_modified_at_ms == modified)
            .then(|| stored.view.clone())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.entries.clear();
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut recent = Recent::load(Some(&dir));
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
        assert_eq!(recent.entries().len(), LIMIT);
        assert_eq!(recent.entries()[0].file_name, "book 11.pdf");
        assert!(
            !recent.remember(&files[0], view(3)).unwrap(),
            "not in the list"
        );
        assert!(recent.remember(&files[5], view(17)).unwrap());
        assert!(!recent.remember(&files[5], view(17)).unwrap());
        recent.opened(&files[5]).unwrap();
        let reloaded = Recent::load(Some(&dir));
        assert_eq!(reloaded.entries()[0].file_name, "book 5.pdf");
        assert_eq!(reloaded.view(&files[5]).unwrap().current_page, 17);
        assert_eq!(reloaded.data["other"]["kept"], true);
        // Other bytes: the position no longer applies.
        fs::write(&files[5], "changed bytes, longer").unwrap();
        assert!(reloaded.view(&files[5]).is_none());
        let mut cleared = reloaded;
        cleared.clear().unwrap();
        assert!(Recent::load(Some(&dir)).entries().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
