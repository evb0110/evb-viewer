//! What a takeover could not bring over. It stays on disk in `<store>/left-out`, no later cleanup
//! takes it, and the reader is told once.
//!
//! `left-out.json` names documents whose directory has no manifest, which stay where they are. A
//! window record that cannot be read is moved into the folder, so it never stops another start.
//!
//! A folder of the store that cannot be read is renamed beside its place, and its contents return at
//! the first start that can read it. An unreadable store is renamed too. It returns as a whole while
//! the new one holds no document and no window that shows one. Otherwise both stay, and every start
//! names the place. The signed originals stay in place, because without them Save could replace a
//! signed file. For a damaged record of one of those, the document gets a new record once the
//! damaged one is safe in the folder.
//!
//! Nothing here stops a start. What cannot be set aside stays in place, and this session leaves the
//! documents it concerns alone.
use super::inspection::{self, Checked};
use crate::{
    shell::catalog::Strings,
    store::{
        drill, fsio,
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
fn rebuilt(root: &Path) -> LeftOut {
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
    left
}

/// The folder that holds the store.
fn above(root: &Path) -> &Path {
    root.parent().unwrap_or(root)
}

fn unread_name(folder: &Path) -> PathBuf {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    folder.with_file_name(format!("{name}{UNREAD}{}", fsio::random_hex(4)))
}

/// The path from the folder that holds the store, as the list names a folder.
fn listed_name(root: &Path, folder: &Path) -> String {
    let name = folder.strip_prefix(above(root)).unwrap_or(folder);
    name.to_string_lossy().into_owned()
}

/// Every document that can be listed now, for a folder that could not be read and stays in place.
fn every_document(root: &Path) -> Vec<String> {
    fsio::list(&root.join(DOCUMENTS_DIR)).unwrap_or_default()
}

/// Renames an unreadable folder. macOS 15 refuses that for a folder its owner cannot write to, so the
/// owner gets access for the rename only. The folder keeps its own permissions.
fn set_aside(folder: &Path, target: &Path) -> io::Result<()> {
    drill::point("store-aside")?;
    let renamed = fsio::retry_windows(|| std::fs::rename(folder, target));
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

/// Stores an earlier start could not read, beside `root`.
fn stores_aside(root: &Path) -> Vec<PathBuf> {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let prefix = format!("{name}{UNREAD}");
    fsio::list(above(root))
        .unwrap_or_default()
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .map(|name| above(root).join(name))
        .collect()
}

/// Whether a store holds no document, no window that shows one and nothing that was set aside in it.
/// A missing store holds nothing. An entry it does not know counts as work.
fn holds_nothing(root: &Path) -> io::Result<bool> {
    let entries = |dir: &Path| -> io::Result<Vec<String>> {
        fsio::assert_no_symlink(dir)?;
        let mut names = fsio::list(dir)?;
        names.retain(|name| name != ".DS_Store");
        Ok(names)
    };
    for name in entries(root)? {
        let folder = root.join(&name);
        for entry in entries(&folder)? {
            let nothing = match name.as_str() {
                WORKSPACES_DIR => {
                    inspection::interrupted_write(&entry).is_some()
                        || inspection::shows_nothing(&folder.join(&entry))?
                }
                DIR => {
                    entry == FILE_NAME || inspection::interrupted_write(&entry) == Some(FILE_NAME)
                }
                _ => false,
            };
            if !nothing {
                return Ok(false);
            }
        }
        if ![DOCUMENTS_DIR, WORKSPACES_DIR, signed::DIR, DIR].contains(&name.as_str()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Puts the store of an earlier start back once it can be read again and `root` holds no work. A cut
/// between the two renames leaves no store at `root`, so the next start finishes the return.
fn take_back_store(root: &Path) -> io::Result<()> {
    let mut aside = Vec::new();
    for store in stores_aside(root) {
        match fsio::assert_no_symlink(&store).and_then(|()| holds_nothing(&store)) {
            // The new store of an earlier return.
            Ok(true) => {
                let _ = std::fs::remove_dir_all(&store);
            }
            // Something in it can still be unreadable. Its own folders come back by themselves.
            _ if fsio::assert_no_symlink(&store).is_ok() && fsio::list(&store).is_ok() => {
                aside.push(store);
            }
            _ => {}
        }
    }
    let modified = |store: &PathBuf| store.metadata().and_then(|meta| meta.modified()).ok();
    let Some(store) = aside.into_iter().max_by_key(modified) else {
        return Ok(());
    };
    if !holds_nothing(root)? {
        return Ok(());
    }
    let new = unread_name(root);
    let moved = root.try_exists()?;
    if moved {
        fsio::retry_windows(|| std::fs::rename(root, &new))?;
    }
    drill::point("store-return")?;
    if let Err(error) = fsio::retry_windows(|| std::fs::rename(&store, root)) {
        if moved {
            std::fs::rename(&new, root)?;
        }
        return Err(error);
    }
    fsio::sync_parent(root);
    if moved {
        // Whatever stays goes at a later start.
        let _ = std::fs::remove_dir_all(&new);
    }
    Ok(())
}

/// Puts back what an earlier start could not read. Returns whether anything came back into a folder
/// of the store: no window record may name it any more.
pub(super) fn take_back(root: &Path) -> bool {
    if let Err(error) = take_back_store(root) {
        stderr_line!("evb-viewer-next: a store that was set aside stays there: {error}");
    }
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

/// Sets the folder of the list aside, and names its place in the new list.
fn set_list_aside(root: &Path, left: &mut LeftOut) -> io::Result<()> {
    let target = unread_name(&dir(root));
    set_aside(&dir(root), &target)?;
    left.folders.insert(listed_name(root, &target), Notice::Due);
    Ok(())
}

/// Writes the list. When its folder takes no file, a new folder does.
fn record(root: &Path, left: &mut LeftOut) -> io::Result<()> {
    let Err(error) = save(root, left) else {
        return Ok(());
    };
    set_list_aside(root, left).map_err(|_| error)?;
    save(root, left)
}

/// Records what was left out, sets unreadable folders and records aside, and returns every document
/// this session must leave alone.
pub(super) fn keep(root: &Path, mut checked: Checked) -> BTreeSet<String> {
    let mut refused = checked.refused;
    if checked.unread_folders.iter().any(|folder| folder == root) {
        // `untold` finds it by its name.
        let new = set_aside(root, &unread_name(root)).and_then(|()| fsio::ensure_dir(root));
        if let Err(error) = new {
            stderr_line!("evb-viewer-next: the document store stays as it is: {error}");
            // Nothing in it was checked, so nothing in it opens.
            refused.extend(every_document(root));
            // While it cannot be read, `untold` names it without the list.
            if let Ok(mut left) = load(root) {
                left.folders.insert(listed_name(root, root), Notice::Due);
                let _ = save(root, &left);
            }
            return refused;
        }
        checked.unread_folders.clear();
    }
    let mut lost = false;
    let mut listed = true;
    let known = checked.patience.read(|| {
        drill::point("left-out-read")?;
        load(root)
    });
    let mut left = known.unwrap_or_else(|error| {
        stderr_line!("evb-viewer-next: the list of what was left out is made anew: {error}");
        lost = true;
        let mut left = rebuilt(root);
        if let Err(error) = set_list_aside(root, &mut left) {
            // The unread list must not be replaced.
            stderr_line!("evb-viewer-next: the unread list stays in place: {error}");
            listed = false;
        }
        left
    });
    let known = left.clone();
    for (id, notice) in checked.left_out {
        left.documents.entry(id).or_insert(notice);
    }
    let mut folders = Vec::new();
    for folder in checked.unread_folders {
        let place = if folder == root.join(signed::DIR) {
            folder
        } else {
            let target = unread_name(&folder);
            folders.push((folder, target.clone()));
            target
        };
        left.folders
            .entry(listed_name(root, &place))
            .or_insert(Notice::Due);
    }
    let mut originals = Vec::new();
    for (id, original) in checked.unread_originals {
        let kept = format!("{id}.{}.json", fsio::random_hex(4));
        left.originals.insert(kept.clone(), Notice::Due);
        originals.push((id, original, dir(root).join(signed::DIR).join(kept)));
    }
    if listed
        && (lost || left != known)
        && let Err(error) = record(root, &mut left)
    {
        stderr_line!("evb-viewer-next: what was left out cannot be recorded: {error}");
        listed = false;
    }
    refused.extend(left.documents.keys().cloned());
    if !listed {
        // Without a record nothing moves. What could not be checked does not open.
        if folders
            .iter()
            .any(|(folder, _)| *folder == root.join(DOCUMENTS_DIR))
        {
            refused.extend(checked.named);
            refused.extend(every_document(root));
        }
        refused.extend(originals.into_iter().map(|(id, ..)| id));
        return refused;
    }
    for (folder, target) in folders {
        if let Err(error) = set_aside(&folder, &target) {
            stderr_line!(
                "evb-viewer-next: {} stays in place: {error}",
                folder.display()
            );
            if folder == root.join(DOCUMENTS_DIR) {
                refused.extend(checked.named.iter().cloned());
                refused.extend(every_document(root));
            }
            left.folders
                .entry(listed_name(root, &folder))
                .or_insert(Notice::Due);
            if let Err(error) = save(root, &left) {
                stderr_line!("evb-viewer-next: its place cannot be recorded: {error}");
            }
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
    refused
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

/// A store that was set aside is named at every start until it returns or the reader moves it.
pub(crate) fn untold(root: &Path) -> Untold {
    let mut untold = listed(root).unwrap_or_else(|error| {
        stderr_line!("evb-viewer-next: what was left out cannot be read: {error}");
        let place = if fsio::list(root).is_ok() {
            dir(root)
        } else {
            root.to_owned()
        };
        Untold {
            folders: vec![listed_name(root, &place)],
            ..Untold::default()
        }
    });
    for store in stores_aside(root) {
        untold.folders.push(listed_name(root, &store));
    }
    untold
}

fn listed(root: &Path) -> io::Result<Untold> {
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
