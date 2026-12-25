//! What a takeover could not bring over. It stays on disk in `<store>/left-out`, no later cleanup
//! takes it, and the reader is told once.
//!
//! `left-out.json` names documents whose directory has no manifest, which stay where they are. A
//! window record that cannot be read is moved into the folder, so it never stops another start. Of
//! unsaved changes read only in part, a copy goes there before the next edit replaces them.
use crate::{
    shell::catalog::Strings,
    store::{
        fsio,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const DIR: &str = "left-out";
const FILE_NAME: &str = "left-out.json";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Notice {
    Due,
    /// Told already, or nothing in it that the reader could miss.
    Settled,
}

#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct LeftOut {
    documents: BTreeMap<String, Notice>,
    told_windows: BTreeSet<String>,
}

fn dir(root: &Path) -> PathBuf {
    root.join(DIR)
}

fn load(root: &Path) -> io::Result<LeftOut> {
    fsio::assert_no_symlink(&dir(root))?;
    match std::fs::read(dir(root).join(FILE_NAME)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if fsio::is_missing(&error) => Ok(LeftOut::default()),
        Err(error) => Err(error),
    }
}

fn save(root: &Path, left: &LeftOut) -> io::Result<()> {
    fsio::write_atomic(&dir(root).join(FILE_NAME), &serde_json::to_vec(left)?)
}

/// Every document without a manifest, for a list that no longer says which ones it protects.
fn rebuilt(root: &Path) -> io::Result<LeftOut> {
    let documents = root.join(DOCUMENTS_DIR);
    let mut left = LeftOut::default();
    for id in fsio::list(&documents)? {
        if manifest::is_store_id(&id) && !documents.join(&id).join(MANIFEST_NAME).try_exists()? {
            left.documents.insert(id, Notice::Settled);
        }
    }
    save(root, &left)?;
    Ok(left)
}

/// Records `documents` before anything moves, sets the window records aside, and returns every
/// document this session must leave alone.
pub(super) fn keep(
    root: &Path,
    documents: &BTreeMap<String, Notice>,
    windows: &[PathBuf],
) -> io::Result<BTreeSet<String>> {
    let mut left = load(root).or_else(|error| {
        stderr_line!("evb-viewer-next: the list of what was left out is made anew: {error}");
        rebuilt(root)
    })?;
    let known = left.documents.len();
    for (id, notice) in documents {
        left.documents.entry(id.clone()).or_insert(*notice);
    }
    if left.documents.len() != known {
        save(root, &left)?;
    }
    for window in windows {
        let name = window.file_stem().unwrap_or_default().to_string_lossy();
        let target = dir(root).join(format!("{name}.{}.json", fsio::random_hex(4)));
        // A record that cannot be moved stays in place. The claim reports it and removes nothing.
        if let Err(error) =
            fsio::ensure_dir(&dir(root)).and_then(|()| std::fs::rename(window, target))
        {
            stderr_line!("evb-viewer-next: window record {name} cannot be set aside: {error}");
        }
    }
    Ok(left.documents.into_keys().collect())
}

/// Stands between the document and the file name of a copy `keep_changes` made.
const CHANGES: &str = ".drafts-";

/// Keeps a copy of the unsaved changes `drafts` of `document`, once: a new edit stores them anew.
pub(crate) fn keep_changes(
    root: &Path,
    document: &str,
    name: &str,
    drafts: &Path,
) -> io::Result<()> {
    let target = dir(root).join(format!("{document}.{name}"));
    fsio::assert_no_symlink(&target)?;
    if target.try_exists()? {
        return Ok(());
    }
    fsio::write_atomic(&target, &std::fs::read(drafts)?)
}

/// What the reader has not been told yet.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Untold {
    documents: Vec<String>,
    /// Window records and unsaved changes in the folder.
    files: Vec<String>,
}

pub(crate) fn untold(root: &Path) -> io::Result<Untold> {
    let left = load(root)?;
    Ok(Untold {
        files: fsio::list(&dir(root))?
            .into_iter()
            .filter(|name| {
                name.ends_with(".json") && name != FILE_NAME && !left.told_windows.contains(name)
            })
            .collect(),
        documents: left
            .documents
            .into_iter()
            .filter(|(_, notice)| *notice == Notice::Due)
            .map(|(id, _)| id)
            .collect(),
    })
}

impl Untold {
    pub(crate) fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.files.is_empty()
    }

    pub(crate) fn notices(&self, root: &Path, strings: &Strings) -> Vec<String> {
        let text = |key, path: PathBuf| {
            strings
                .text(key)
                .replace("{path}", &format!("\u{2068}{}\u{2069}", path.display()))
        };
        let documents = self.documents.iter().map(|id| {
            text(
                "errors.workspace.documentLeftOut",
                root.join(DOCUMENTS_DIR).join(id),
            )
        });
        let files = self.files.iter().map(|name| {
            let key = if name.contains(CHANGES) {
                "errors.workspace.changesLeftOut"
            } else {
                "errors.workspace.windowLeftOut"
            };
            text(key, dir(root).join(name))
        });
        documents.chain(files).collect()
    }

    /// Called once the notices are on screen.
    pub(crate) fn told(self, root: &Path) -> io::Result<()> {
        let mut left = load(root)?;
        for id in self.documents {
            left.documents.insert(id, Notice::Settled);
        }
        left.told_windows.extend(self.files);
        save(root, &left)
    }
}
