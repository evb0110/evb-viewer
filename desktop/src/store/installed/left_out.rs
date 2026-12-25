//! What a takeover could not bring over. It stays on disk in `<store>/left-out`, no later cleanup
//! takes it, and the reader is told once.
//!
//! `left-out.json` names documents whose directory has no manifest, which stay where they are. A
//! window record that cannot be read is moved into the folder, so it never stops another start.
//!
//! A folder of the store that cannot be read is renamed beside its place, and its contents return at
//! the first start that can read it. An unreadable store is renamed too, but does not return by
//! itself, because by then the new one has work of its own. The signed originals stay in place, because without them Save
//! could replace a signed file. For a damaged record of one of those, the document gets a new record
//! once the damaged one is safe in the folder.
use super::inspection::Checked;
use crate::{
    shell::catalog::Strings,
    store::{
        fsio,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME},
        signed,
    },
    workspace::checkpoint::WORKSPACES_DIR,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const DIR: &str = "left-out";
const FILE_NAME: &str = "left-out.json";
const UNREAD: &str = ".unread-";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Notice {
    Due,
    /// Told already, or nothing in it that the reader could miss.
    Settled,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct LeftOut {
    documents: BTreeMap<String, Notice>,
    told_windows: BTreeSet<String>,
    /// Unreadable folders, by their path from the folder that holds the store.
    folders: BTreeMap<String, Notice>,
    /// Damaged records of signed originals, by their file name in `left-out/signed-originals`.
    originals: BTreeMap<String, Notice>,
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
    // A folder that cannot be read is set aside, and `take_back` protects what it holds.
    for id in fsio::list(&documents).unwrap_or_default() {
        if manifest::is_store_id(&id)
            && !documents
                .join(&id)
                .join(MANIFEST_NAME)
                .try_exists()
                .unwrap_or(false)
        {
            left.documents.insert(id, Notice::Settled);
        }
    }
    save(root, &left)?;
    Ok(left)
}

/// The folder that holds the store.
fn above(root: &Path) -> &Path {
    root.parent().unwrap_or(root)
}

fn unread_name(folder: &Path) -> PathBuf {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    folder.with_file_name(format!("{name}{UNREAD}{}", fsio::random_hex(4)))
}

/// Renames an unreadable folder. macOS 15 refuses that for a folder its owner cannot write to, so the
/// owner gets access for the rename only. The folder keeps its own permissions.
fn set_aside(folder: &Path, target: &Path) -> io::Result<()> {
    let renamed = std::fs::rename(folder, target);
    #[cfg(unix)]
    if let Err(error) = &renamed
        && error.kind() == io::ErrorKind::PermissionDenied
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = folder.symlink_metadata()?;
        // Changing the permissions of a link would change its target.
        if meta.is_dir() {
            let own = meta.permissions();
            let mut open = own.clone();
            open.set_mode(own.mode() | 0o700);
            std::fs::set_permissions(folder, open)?;
            let renamed = std::fs::rename(folder, target);
            let place = if renamed.is_ok() { target } else { folder };
            std::fs::set_permissions(place, own)?;
            return renamed;
        }
    }
    renamed
}

/// Puts back what an earlier start could not read. Returns whether anything came back: no window
/// record may name it any more.
pub(super) fn take_back(root: &Path) -> bool {
    let mut returned = false;
    for name in fsio::list(root).unwrap_or_default() {
        let Some((folder, _)) = name.split_once(UNREAD) else {
            continue;
        };
        let aside = root.join(&name);
        if ![DOCUMENTS_DIR, WORKSPACES_DIR].contains(&folder)
            || fsio::assert_no_symlink(&aside).is_err()
        {
            continue;
        }
        let Ok(entries) = fsio::list(&aside) else {
            continue;
        };
        let place = root.join(folder);
        for entry in entries {
            let target = place.join(&entry);
            if target.symlink_metadata().is_ok() {
                continue;
            }
            match fsio::ensure_dir(&place)
                .and_then(|()| std::fs::rename(aside.join(&entry), &target))
            {
                Ok(()) => returned = true,
                Err(error) => {
                    stderr_line!("evb-viewer-next: {entry:?} stays in {name}: {error}");
                }
            }
        }
        // Only an empty folder goes.
        let _ = std::fs::remove_dir(&aside);
    }
    returned
}

/// Keeps the damaged record of `id` as `kept` and protects `original` by a new one. The document is
/// protected at every moment, because the new record replaces the damaged one at once.
fn renew_protection(root: &Path, id: &str, original: &Path, kept: &Path) -> io::Result<()> {
    fsio::ensure_dir(kept.parent().unwrap_or(root))?;
    std::fs::hard_link(root.join(signed::DIR).join(format!("{id}.json")), kept)?;
    signed::write(root, id, &signed::capture(original))
}

/// Records what was left out, sets unreadable folders and records aside, and returns every document
/// this session must leave alone.
pub(super) fn keep(root: &Path, checked: Checked) -> io::Result<BTreeSet<String>> {
    let mut refused = checked.refused;
    let mut folders = Vec::new();
    for folder in checked.unread_folders {
        let target = unread_name(&folder);
        if folder == root {
            // The list below lives in it, so it moves first.
            set_aside(root, &target)?;
            folders.push((None, target));
        } else if folder == root.join(signed::DIR) {
            folders.push((None, folder));
        } else {
            folders.push((Some(folder), target));
        }
    }
    let known = load(root).or_else(|error| {
        stderr_line!("evb-viewer-next: the list of what was left out is made anew: {error}");
        rebuilt(root)
    })?;
    let mut left = known.clone();
    for (id, notice) in checked.left_out {
        left.documents.entry(id).or_insert(notice);
    }
    for (_, place) in &folders {
        if let Ok(place) = place.strip_prefix(above(root)) {
            let place = place.to_string_lossy().into_owned();
            left.folders.entry(place).or_insert(Notice::Due);
        }
    }
    let mut originals = Vec::new();
    for (id, original) in checked.unread_originals {
        let kept = format!("{id}.{}.json", fsio::random_hex(4));
        left.originals.insert(kept.clone(), Notice::Due);
        originals.push((id, original, dir(root).join(signed::DIR).join(kept)));
    }
    if left != known {
        save(root, &left)?;
    }
    for (folder, target) in folders {
        if let Some(folder) = folder {
            set_aside(&folder, &target)?;
        }
    }
    for (id, original, kept) in originals {
        if let Err(error) = renew_protection(root, &id, &original, &kept) {
            stderr_line!("evb-viewer-next: document {id} stays as it is, unprotected: {error}");
            refused.insert(id);
        }
    }
    for window in &checked.unread_windows {
        let name = window.file_stem().unwrap_or_default().to_string_lossy();
        let target = dir(root).join(format!("{name}.{}.json", fsio::random_hex(4)));
        // A record that cannot be moved stays in place. The claim reports it and removes nothing.
        if let Err(error) =
            fsio::ensure_dir(&dir(root)).and_then(|()| std::fs::rename(window, target))
        {
            stderr_line!("evb-viewer-next: window record {name} cannot be set aside: {error}");
        }
    }
    refused.extend(left.documents.into_keys());
    Ok(refused)
}

/// What the reader has not been told yet.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Untold {
    documents: Vec<String>,
    windows: Vec<String>,
    folders: Vec<String>,
    originals: Vec<String>,
}

/// The entries nobody was told about whose place exists. An interrupted start can name one that does
/// not.
fn due(entries: BTreeMap<String, Notice>, place: impl Fn(&str) -> PathBuf) -> Vec<String> {
    entries
        .into_iter()
        .filter(|(name, notice)| *notice == Notice::Due && place(name).symlink_metadata().is_ok())
        .map(|(name, _)| name)
        .collect()
}

fn original_place(root: &Path, name: &str) -> PathBuf {
    dir(root).join(signed::DIR).join(name)
}

pub(crate) fn untold(root: &Path) -> io::Result<Untold> {
    let left = load(root)?;
    Ok(Untold {
        windows: fsio::list(&dir(root))?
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
        folders: due(left.folders, |name| above(root).join(name)),
        originals: due(left.originals, |name| original_place(root, name)),
    })
}

impl Untold {
    pub(crate) fn is_empty(&self) -> bool {
        self.documents.is_empty()
            && self.windows.is_empty()
            && self.folders.is_empty()
            && self.originals.is_empty()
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
        let windows = self
            .windows
            .iter()
            .map(|name| text("errors.workspace.windowLeftOut", dir(root).join(name)));
        let folders = self
            .folders
            .iter()
            .map(|name| text("errors.workspace.folderLeftOut", above(root).join(name)));
        let originals = self.originals.iter().map(|name| {
            text(
                "errors.workspace.protectionLeftOut",
                original_place(root, name),
            )
        });
        folders
            .chain(documents)
            .chain(windows)
            .chain(originals)
            .collect()
    }

    /// Called once the notices are on screen.
    pub(crate) fn told(self, root: &Path) -> io::Result<()> {
        let mut left = load(root)?;
        for id in self.documents {
            left.documents.insert(id, Notice::Settled);
        }
        left.told_windows.extend(self.windows);
        for name in self.folders {
            left.folders.insert(name, Notice::Settled);
        }
        for name in self.originals {
            left.originals.insert(name, Notice::Settled);
        }
        save(root, &left)
    }
}
