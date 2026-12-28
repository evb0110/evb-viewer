//! What a takeover could not bring over. It stays on disk in `<store>/left-out`, no later cleanup
//! takes it, and the reader is told once.
//!
//! `left-out.json` names documents whose directory has no manifest, which stay where they are. One with
//! work in it is named at every start until its manifest is back, and then it opens as any other, until it
//! is moved away, or until the reader wants to hear no more of it. Electron deletes such a directory at its
//! next start. So it gets an empty manifest: Electron keeps what it cannot read, this app takes an empty one
//! for none, and the real one can still come in its place. While that file cannot be written, this session
//! tries again, and every start warns the reader.
//!
//! A window record that cannot be read is moved into the folder, so it never stops another start. Of
//! unsaved changes read only in part, a copy goes there before the next edit replaces them. Its notice
//! counts as told when the reader closes it, and the first Save of the document names it once more. A
//! second store of the same profile stays in its own place, and only its path is noted. So does a damaged list
//! of kept originals, which lies in the profile. Of an interrupted publish to a place that cannot be told, the
//! folder is named, because a version of the file can be left there and the document can forget the record.
//!
//! A folder of the store that cannot be read is renamed beside its place, and its contents return at
//! the first start that can read it. An unreadable store is renamed too. It returns as a whole while
//! the new one holds no unsaved work, and the windows of the new one open beside its own. The new one
//! is renamed and never deleted, and it is named when it alone holds what the reader last saved.
//! Otherwise both stay, and every start names the place. The signed
//! originals stay in place, because without them Save could replace a signed file. For a damaged
//! record of one of those, the document gets a new record once the damaged one is safe in the folder.
//!
//! Nothing here stops a start. What cannot be set aside stays in place, and this session leaves the
//! documents it concerns alone.
use super::inspection::{self, Checked};
use crate::{
    bounded_json::shown,
    shell::catalog::Strings,
    store::{
        drill, fsio, gate, kept_notices,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME},
        signed,
    },
    workspace::checkpoint::{Record, Stored, WORKSPACES_DIR},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const DIR: &str = "left-out";
const FILE_NAME: &str = "left-out.json";
pub(super) const UNREAD: &str = ".unread-";
/// A store without unsaved work that made room for the one that returned.
const REPLACED: &str = ".replaced-";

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
    /// Keep the first name in the format earlier versions read. Later recoveries can add others.
    unsaved: BTreeMap<String, String>,
    additional_unsaved: BTreeMap<String, BTreeSet<String>>,
    /// Earlier drafts already missing when a combined draft was read, relative to documents.
    missing_drafts: BTreeSet<PathBuf>,
    /// Unreadable folders, by their path from the folder that holds the store, and other stores of
    /// this profile with work in them, by their whole path.
    folders: BTreeMap<String, Notice>,
    /// Damaged records of signed originals, by their file name in `left-out/signed-originals`.
    originals: BTreeMap<String, Notice>,
    /// Interrupted publishes to a place that cannot be told, by `publish`.
    publishes: BTreeMap<String, Notice>,
    /// The damaged lists of kept originals the reader was told about, by their file name in the profile.
    told_lists: BTreeSet<String>,
}

/// Names a publish by its destination and its own staging name.
pub(super) fn publish(destination: &str, temp: Option<&str>) -> String {
    format!("{destination}\n{}", temp.unwrap_or_default())
}

pub(crate) fn dir(root: &Path) -> PathBuf {
    root.join(DIR)
}

pub(crate) fn keep_window(root: &Path, owner: &str, bytes: &[u8]) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let name = format!(
        "{owner}.{}.json",
        crate::store::witness::hex(&Sha256::digest(bytes))
    );
    if durable_copy(root, &name, Some(bytes))? {
        return Ok(());
    }
    publish_copy(root, &name, bytes)
}

fn document_place(root: &Path, id: &str) -> PathBuf {
    root.join(DOCUMENTS_DIR).join(id)
}

fn load(root: &Path) -> io::Result<LeftOut> {
    fsio::assert_no_symlink(&dir(root))?;
    match std::fs::read(dir(root).join(FILE_NAME)) {
        Ok(bytes) => {
            let mut left: LeftOut = serde_json::from_slice(&bytes)?;
            left.unsaved.retain(|id, name| belongs_to(id, name));
            left.additional_unsaved.retain(|id, names| {
                names.retain(|name| belongs_to(id, name));
                !names.is_empty()
            });
            Ok(left)
        }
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
        let dir = documents.join(&id);
        if manifest::is_store_id(&id) && !manifest::is_in(&dir).unwrap_or(false) {
            let notice = if inspection::is_unproved(&dir) {
                Notice::Due
            } else {
                Notice::Settled
            };
            left.documents.insert(id, notice);
        }
    }
    left
}

/// The folder that holds the store.
fn above(root: &Path) -> &Path {
    root.parent().unwrap_or(root)
}

fn aside_name(folder: &Path, kind: &str) -> PathBuf {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    folder.with_file_name(format!("{name}{kind}{}", fsio::random_hex(4)))
}

fn unread_name(folder: &Path) -> PathBuf {
    aside_name(folder, UNREAD)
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
pub(super) fn stores_aside(root: &Path) -> io::Result<Vec<PathBuf>> {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let prefix = format!("{name}{UNREAD}");
    let mut names = fsio::list(above(root))?;
    names.retain(|name| name.starts_with(&prefix));
    Ok(names
        .into_iter()
        .map(|name| above(root).join(name))
        .collect())
}

/// The folders that hold the work of another store: what an earlier start moved aside, and the store.
fn places(store: &Path) -> Vec<PathBuf> {
    let mut places = stores_aside(store).unwrap_or_default();
    if !matches!(super::work_inside(store), Ok(None)) {
        places.push(store.to_owned());
    }
    places
}

/// The windows of a store without unsaved work, by the names of their records, or `None` when it holds
/// some. A missing store holds nothing. An entry it does not know counts as work, and so does whatever
/// cannot be read, as an error.
fn windows_without_work(root: &Path) -> io::Result<Option<Vec<(String, Stored)>>> {
    let entries = |dir: &Path| -> io::Result<Vec<String>> {
        fsio::assert_no_symlink(dir)?;
        let mut names = fsio::list(dir)?;
        names.retain(|name| name != ".DS_Store");
        Ok(names)
    };
    let mut windows = Vec::new();
    for name in entries(root)? {
        let folder = root.join(&name);
        for entry in entries(&folder)? {
            let place = folder.join(&entry);
            let clean = match name.as_str() {
                // A folder of an unknown name can hold work of a later version.
                DOCUMENTS_DIR => {
                    manifest::is_store_id(&entry) && inspection::is_without_work(&place)?
                }
                WORKSPACES_DIR if inspection::interrupted_write(&entry).is_some() => true,
                WORKSPACES_DIR => {
                    let stored = match inspection::window(&place)?.0 {
                        Record::Window(stored) => stored,
                        // No view to carry. A missing directory can be one an interrupted
                        // import still brings.
                        Record::DirectoryOnly(ids) => {
                            let documents = root.join(DOCUMENTS_DIR);
                            if !ids.values().all(|id| documents.join(id).is_dir()) {
                                return Ok(None);
                            }
                            continue;
                        }
                    };
                    if stored.partial {
                        return Ok(None);
                    }
                    let mut shown = stored.workspace.tabs.iter().filter(|t| t.has_document());
                    // A tab without a file shows a document that only the store can hold. A directory
                    // that is missing can be one an interrupted import still brings.
                    let documents = root.join(DOCUMENTS_DIR);
                    let clean = shown.clone().all(|tab| tab.source_ref.is_some())
                        && stored
                            .directories
                            .values()
                            .all(|id| documents.join(id).is_dir());
                    if shown.next().is_some() || stored.workspace.not_reopened.is_some() {
                        windows.push((entry, stored));
                    }
                    clean
                }
                DIR => {
                    entry == FILE_NAME || inspection::interrupted_write(&entry) == Some(FILE_NAME)
                }
                _ => false,
            };
            if !clean {
                return Ok(None);
            }
        }
        if ![DOCUMENTS_DIR, WORKSPACES_DIR, signed::DIR, DIR].contains(&name.as_str()) {
            return Ok(None);
        }
    }
    Ok(Some(windows))
}

/// What the list of `root` says of places outside of it: the ones nobody was told about yet, and the damaged
/// lists of kept originals the reader knows of. The list goes away with `root`.
fn outside(root: &Path) -> io::Result<LeftOut> {
    let left = load(root)?;
    let mut folders = due(left.folders, |name| above(root).join(name));
    folders.retain(|name| !above(root).join(name).starts_with(root));
    let is_due = |names: Vec<String>| names.into_iter().map(|name| (name, Notice::Due)).collect();
    Ok(LeftOut {
        folders: is_due(folders),
        publishes: is_due(due(left.publishes, |_| root.to_owned())),
        told_lists: left.told_lists,
        ..LeftOut::default()
    })
}

/// Whether a document in `root` was saved to a file that is out of reach now, or may have other bytes. So may
/// any document where they cannot be listed.
fn holds_only_copies(root: &Path) -> bool {
    let documents = root.join(DOCUMENTS_DIR);
    let listed = drill::point("only-copies-read").and_then(|()| fsio::list(&documents));
    let Ok(ids) = listed else {
        return true;
    };
    ids.iter()
        .filter(|id| manifest::is_store_id(id))
        .any(|id| inspection::is_only_copy(&documents.join(id)).unwrap_or(true))
}

/// Writes `windows` into `store`. Their documents had nothing unsaved, so each tab opens its file.
/// Returns the records written, and whether all of them are there. A return that was cut can have
/// written some before.
fn carry_windows(store: &Path, windows: Vec<(String, Stored)>) -> (Vec<PathBuf>, bool) {
    let mut written = Vec::new();
    let mut all = true;
    for (name, mut stored) in windows {
        stored.directories.clear();
        let target = store.join(WORKSPACES_DIR).join(name);
        let bytes = stored.encode();
        let result = match target.symlink_metadata() {
            Err(error) if fsio::is_missing(&error) => fsio::write_atomic(&target, &bytes),
            Ok(meta) if meta.is_file() && std::fs::read(&target).is_ok_and(|own| own == bytes) => {
                continue;
            }
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => written.push(target),
            Err(error) => {
                stderr_line!("evb-viewer-next: a window is not carried over: {error}");
                all = false;
            }
        }
    }
    (written, all)
}

/// Puts the store of an earlier start back once it can be read again and `root` holds no unsaved work.
/// What the new store has to pass on is in the old one before anything moves. So a cut before the renames
/// repeats the return, and after one between them, which leaves no store at `root`, the next start ends it.
pub(super) fn take_back_store(root: &Path) -> io::Result<()> {
    // Something in it can still be unreadable. Its own folders come back by themselves.
    let aside = stores_aside(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|store| fsio::assert_no_symlink(store).is_ok() && fsio::list(store).is_ok());
    let modified = |store: &PathBuf| store.metadata().and_then(|meta| meta.modified()).ok();
    let Some(store) = aside.max_by_key(modified) else {
        return Ok(());
    };
    let Some(windows) = windows_without_work(root)? else {
        return Ok(());
    };
    // The old app could start as soon as the store is back.
    let documents = store.join(DOCUMENTS_DIR);
    fsio::assert_no_symlink(&documents)?;
    for id in fsio::list(&documents)? {
        if manifest::is_store_id(&id) {
            mark_returning(&documents.join(id))?;
        }
    }
    let new = aside_name(root, REPLACED);
    let only_copies = holds_only_copies(root);
    let mut passed_on = outside(root)?;
    let (written, all) = carry_windows(&store, windows);
    let undo = |error| {
        for record in &written {
            let _ = std::fs::remove_file(record);
        }
        Err(error)
    };
    if only_copies {
        // By its whole path it is named as a place with work in it.
        let place = new.to_string_lossy().into_owned();
        passed_on.folders.insert(place, Notice::Due);
    } else if !all {
        let place = listed_name(root, &new);
        passed_on.folders.insert(place, Notice::Due);
    }
    if passed_on != LeftOut::default() {
        let named = load(&store).and_then(|mut left| {
            left.folders.extend(passed_on.folders);
            left.publishes.extend(passed_on.publishes);
            left.told_lists.extend(passed_on.told_lists);
            save(&store, &left)
        });
        if let Err(error) = named {
            return undo(error);
        }
    }
    drill::point("store-carried")?;
    let moved = root.try_exists()?;
    if moved && let Err(error) = fsio::retry_windows(|| std::fs::rename(root, &new)) {
        return undo(error);
    }
    drill::point("store-return")?;
    if let Err(error) = fsio::retry_windows(|| std::fs::rename(&store, root)) {
        if moved {
            std::fs::rename(&new, root)?;
        }
        return undo(error);
    }
    fsio::sync_parent(root);
    Ok(())
}

/// Puts back what an earlier start could not read. Returns whether anything came back into a folder
/// of the store: no window record may name it any more. And the folders that cannot be read, or where a
/// document stays because the old app would delete it from the store.
pub(super) fn take_back(root: &Path) -> (bool, Vec<PathBuf>) {
    if let Err(error) = take_back_store(root) {
        stderr_line!("evb-viewer-next: a store that was set aside stays there: {error}");
    }
    let mut returned = false;
    let mut still_aside = Vec::new();
    for name in fsio::list(root).unwrap_or_default() {
        let Some((folder, _)) = name.split_once(UNREAD) else {
            continue;
        };
        let aside = root.join(&name);
        if ![DOCUMENTS_DIR, WORKSPACES_DIR].contains(&folder) {
            continue;
        }
        let listed = fsio::assert_no_symlink(&aside).and_then(|()| fsio::list(&aside));
        let entries = match listed {
            Ok(entries) => entries,
            Err(error) => {
                stderr_line!("evb-viewer-next: {name} cannot be read yet: {error}");
                still_aside.push(aside);
                continue;
            }
        };
        let place = root.join(folder);
        for entry in entries {
            let target = place.join(&entry);
            if target.symlink_metadata().is_ok() {
                continue;
            }
            let source = aside.join(&entry);
            if folder == DOCUMENTS_DIR
                && manifest::is_store_id(&entry)
                && let Err(error) = mark_returning(&source)
            {
                stderr_line!("evb-viewer-next: document {entry} stays in {name}: {error}");
                if !still_aside.contains(&aside) {
                    still_aside.push(aside.clone());
                }
                continue;
            }
            match fsio::ensure_dir(&place).and_then(|()| std::fs::rename(&source, &target)) {
                Ok(()) => returned = true,
                Err(error) => {
                    stderr_line!("evb-viewer-next: {entry:?} stays in {name}: {error}");
                }
            }
        }
        // Only an empty folder goes.
        let _ = std::fs::remove_dir(&aside);
    }
    (returned, still_aside)
}

/// Keeps the damaged record of `id` as `kept` and protects `original` by a new one. The document is
/// protected at every moment, because the new record replaces the damaged one at once.
fn renew_protection(root: &Path, id: &str, original: &Path, kept: &Path) -> io::Result<()> {
    fsio::ensure_dir(kept.parent().unwrap_or(root))?;
    std::fs::hard_link(root.join(signed::DIR).join(format!("{id}.json")), kept)?;
    signed::write(root, id, &signed::capture(original))
}

/// Sets the folder of the list aside, and names its place in the new list.
fn set_list_aside(root: &Path, left: &mut LeftOut) -> io::Result<PathBuf> {
    let target = unread_name(&dir(root));
    set_aside(&dir(root), &target)?;
    left.folders.insert(listed_name(root, &target), Notice::Due);
    Ok(target)
}

/// Writes the list. When its folder takes no file, a new folder does.
fn record(root: &Path, left: &mut LeftOut) -> io::Result<()> {
    let Err(error) = save(root, left) else {
        return Ok(());
    };
    let aside = set_list_aside(root, left).map_err(|_| error)?;
    save(root, left).inspect_err(|_| {
        // A full disk takes no list anywhere. The earlier one goes back, because it still protects.
        let _ = std::fs::remove_dir(dir(root));
        if let Err(error) = std::fs::rename(&aside, dir(root)) {
            stderr_line!("evb-viewer-next: the earlier list stays set aside: {error}");
        }
    })
}

/// Whether `folder` is a real directory of the store. What a link leads to belongs to somebody else.
fn is_own(folder: &Path) -> bool {
    fsio::assert_no_symlink(folder).is_ok()
        && folder.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// Whether the old app would delete `folder` and work in it.
fn is_exposed(folder: &Path) -> bool {
    let manifest = folder.join(MANIFEST_NAME).symlink_metadata();
    is_own(folder)
        && manifest.is_err_and(|error| fsio::is_missing(&error))
        && inspection::is_unproved(folder)
}

/// Puts an empty manifest into `place` if it is a document directory the old app would delete. It takes no
/// space for data, and no file in the directory has to be free. A mark that is there already can be from a
/// start that could not flush it, so it is flushed again. Any other directory stays as it is.
fn mark_folder(place: &Path) -> io::Result<()> {
    if !is_own(place) || !inspection::is_unproved(place) {
        return Ok(());
    }
    drill::point("left-out-mark")?;
    // `protect` comes here during the session, which can end meanwhile.
    let _write = gate::write()?;
    let mut options = std::fs::File::options();
    // A manifest that comes back meanwhile stays as it is.
    options.write(true).create(true).truncate(false);
    fsio::sync_file(&options.open(place.join(MANIFEST_NAME))?)?;
    fsio::where_able(drill::point("left-out-mark-flush").and_then(|()| fsio::sync_dir(place)))
}

/// `mark_folder` for a directory that is to return to the store. Where it cannot be told whether the old app
/// would delete it, it has to stay set aside. A link returns as it is: the old app removes only the link.
/// The caller has made sure that no link leads to `place`.
fn mark_returning(place: &Path) -> io::Result<()> {
    let meta = place.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(());
    }
    if !meta.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    manifest::is_in(place)?;
    mark_folder(place)
}

/// Marks each of the documents, and returns the folders that are not yet safe from the old app.
pub(super) fn mark<'a>(root: &Path, ids: impl IntoIterator<Item = &'a String>) -> Vec<PathBuf> {
    let mut exposed = Vec::new();
    for id in ids.into_iter().filter(|id| manifest::is_store_id(id)) {
        let place = document_place(root, id);
        if let Err(error) = mark_folder(&place) {
            stderr_line!("evb-viewer-next: document {id} is open to an older version: {error}");
            exposed.push(place);
        }
    }
    exposed
}

/// Why a start failed, with the folders the old app would delete, which the reader can start next.
#[derive(Debug)]
struct Exposed {
    folders: Vec<PathBuf>,
    error: io::Error,
}

impl std::fmt::Display for Exposed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for Exposed {}

/// `error` of a start that `mark` could not make safe.
pub(crate) fn with_exposed(error: io::Error, folders: Vec<PathBuf>) -> io::Error {
    if folders.is_empty() {
        return error;
    }
    io::Error::new(error.kind(), Exposed { folders, error })
}

/// The error of a failed start itself, and the folders the old app would delete.
pub(crate) fn exposed_by(error: &io::Error) -> (&io::Error, &[PathBuf]) {
    let inner = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Exposed>());
    match inner {
        Some(exposed) => (&exposed.error, &exposed.folders),
        None => (error, &[]),
    }
}

/// Records what was left out, sets unreadable folders and records aside, and returns every document
/// this session must leave alone, with what the list on disk does not name. `store` is another store of
/// this profile with work in it.
pub(super) fn keep(
    root: &Path,
    mut checked: Checked,
    store: Option<&Path>,
) -> (BTreeSet<String>, Untold) {
    let mut refused = checked.refused;
    let mut unrecorded = Untold::default();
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
            return (refused, unrecorded);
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
    let documents = root.join(DOCUMENTS_DIR);
    left.documents.retain(|id, _| {
        refused.contains(id)
            || checked.unclaimed.contains(id)
            || !manifest::is_in(&documents.join(id)).unwrap_or(false)
    });
    for (id, notice) in checked.left_out {
        left.documents.entry(id).or_insert(notice);
    }
    for publish in checked.publishes.values().flatten() {
        left.publishes.entry(publish.clone()).or_insert(Notice::Due);
    }
    for place in store.map(places).unwrap_or_default() {
        let name = listed_name(root, &place);
        if super::last_work(&place).is_err() {
            left.folders.insert(name, Notice::Due);
        } else {
            left.folders.entry(name).or_insert(Notice::Due);
        }
    }
    // Told again, also after the reader wanted to hear no more of the folder.
    for place in checked.still_aside {
        left.folders.insert(listed_name(root, &place), Notice::Due);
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
        let originals = originals.into_iter().map(|(id, ..)| id);
        let documents: Vec<_> = checked.publishes.into_keys().chain(originals).collect();
        unrecorded.documents = due_documents(root, left.documents);
        unrecorded.documents.extend(documents.iter().cloned());
        refused.extend(documents);
        unrecorded.publishes = due(left.publishes, |_| root.to_owned());
        unrecorded.folders = due(left.folders, |name| above(root).join(name));
        let in_place = folders.iter().map(|(folder, _)| listed_name(root, folder));
        unrecorded.folders.extend(in_place);
        return (refused, unrecorded);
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
            let name = listed_name(root, &folder);
            left.folders.entry(name.clone()).or_insert(Notice::Due);
            if let Err(error) = save(root, &left) {
                stderr_line!("evb-viewer-next: its place cannot be recorded: {error}");
                unrecorded.folders.push(name);
            }
        }
    }
    for (id, original, kept) in originals {
        if let Err(error) = renew_protection(root, &id, &original, &kept) {
            stderr_line!("evb-viewer-next: document {id} stays as it is, unprotected: {error}");
            unrecorded.documents.push(id.clone());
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
    (refused, unrecorded)
}

/// Tries again, during the session, to keep the old app from the documents that `mark` could not make safe.
/// Returns whether there is still something to do. A list that cannot be read can name more of them.
pub(crate) fn protect(root: &Path, unrecorded: &Untold) -> bool {
    let mut ids = unrecorded.documents.clone();
    let listed = load(root).map(|left| ids.extend(left.documents.into_keys()));
    if let Err(error) = &listed {
        stderr_line!("evb-viewer-next: what was left out cannot be read: {error}");
    }
    !mark(root, &ids).is_empty() || listed.is_err()
}

/// Stands between the document and the file name of a copy `keep_changes` made.
const CHANGES: &str = ".drafts-";

/// A Save, a start and a dismissed notice can change the list at once.
static LIST: Mutex<()> = Mutex::new(());

fn change<T>(root: &Path, change: impl FnOnce(&mut LeftOut) -> T) -> io::Result<T> {
    let _held = LIST.lock().unwrap_or_else(PoisonError::into_inner);
    let before = load(root)?;
    let mut left = before.clone();
    let done = change(&mut left);
    if left != before {
        save(root, &left)?;
    }
    Ok(done)
}

const SUFFIX_BYTES: usize = 4;

fn alternate_stem(name: &str) -> Option<&str> {
    let (stem, suffix) = name.strip_suffix(".json")?.rsplit_once('-')?;
    (suffix.len() == SUFFIX_BYTES * 2 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(stem)
}

/// A restored index cannot point outside the folder or at another document's copy.
fn belongs_to(document: &str, name: &str) -> bool {
    let Some((id, draft)) = name.split_once('.') else {
        return false;
    };
    id == document
        && manifest::is_store_id(id)
        && (manifest::is_drafts_file(draft)
            || alternate_stem(draft)
                .is_some_and(|stem| manifest::is_drafts_file(&format!("{stem}.json"))))
}

/// Check the bytes while the source is available. At startup and Save the source may be gone,
/// but the file and both directory entries must still be durable before we name it.
fn durable_copy(root: &Path, name: &str, expected: Option<&[u8]>) -> io::Result<bool> {
    let folder = dir(root);
    let target = folder.join(name);
    let meta = match fsio::entry(&target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
        Ok(meta) => meta,
    };
    if !meta.is_file() {
        return Ok(false);
    }
    if let Some(bytes) = expected
        && (meta.len() != bytes.len() as u64 || std::fs::read(&target)? != bytes)
    {
        return Ok(false);
    }
    // Windows flushes only through a handle that may write.
    let file = std::fs::File::options()
        .read(true)
        .write(cfg!(windows))
        .open(target)?;
    fsio::sync_file(&file)?;
    fsio::sync_dir(&folder)?;
    fsio::sync_dir(root)?;
    Ok(true)
}

/// Only verified bytes get a visible copy name. Never replace a file that arrived meanwhile.
/// The start and a worker of the session come here, and the session can end meanwhile: the exit waits for this
/// change or it does not begin.
fn publish_copy(root: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let _write = gate::write()?;
    let folder = dir(root);
    std::fs::create_dir_all(&folder)?;
    // A previous attempt may have made the folder without syncing its entry.
    fsio::sync_dir(root)?;
    let temp = folder.join(format!("{}.tmp", fsio::random_uuid()));
    let mut file = fsio::private_file(&mut std::fs::File::options())
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        fsio::sync_file(&file)?;
        drop(file);
        if std::fs::read(&temp)? != bytes {
            return Err(fsio::invalid("the copy of the draft changed"));
        }
        fsio::create_from(&temp, &folder.join(name))?;
        fsio::sync_dir(&folder)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

impl LeftOut {
    fn owe(&mut self, document: &str, copy: String) {
        let first = self
            .unsaved
            .entry(document.to_owned())
            .or_insert_with(|| copy.clone());
        if *first != copy {
            self.additional_unsaved
                .entry(document.to_owned())
                .or_default()
                .insert(copy);
        }
    }

    fn take_unsaved(&mut self, document: &str) -> impl Iterator<Item = String> + use<> {
        self.unsaved.remove(document).into_iter().chain(
            self.additional_unsaved
                .remove(document)
                .into_iter()
                .flatten(),
        )
    }
}

/// The combined draft has already been kept. Only a genuinely absent earlier source can be
/// skipped. A link, a refused name or a file the directory still lists is not proof of absence.
pub(crate) fn keep_earlier(root: &Path, document: &str, name: &str) -> io::Result<()> {
    let folder = document_place(root, document);
    let path = folder.join(name);
    match fsio::entry(&path) {
        Ok(meta) if meta.is_file() => keep_changes(root, document, name, &path).map(drop),
        Ok(_) => Err(fsio::invalid("the earlier draft is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // fsio::list treats a missing folder as empty. Here the folder itself must be readable.
            for entry in std::fs::read_dir(&folder)? {
                if entry?.file_name() == name {
                    return Err(error);
                }
            }
            change(root, |left| {
                left.missing_drafts.insert(Path::new(document).join(name));
            })
        }
        Err(error) => Err(error),
    }
}

/// A start that stopped after publishing the copy may never have recorded its name.
fn keep_copy(root: &Path, document: &str, name: &str, bytes: &[u8]) -> io::Result<String> {
    let usual = format!("{document}.{name}");
    let stem = usual
        .strip_suffix(".json")
        .ok_or_else(|| fsio::invalid("invalid draft name"))?;
    for copy in load(root)?.take_unsaved(document).chain([usual.clone()]) {
        if durable_copy(root, &copy, Some(bytes))? {
            return Ok(copy);
        }
    }
    let folder = dir(root);
    for copy in fsio::list(&folder)? {
        if alternate_stem(&copy) == Some(stem) && durable_copy(root, &copy, Some(bytes))? {
            return Ok(copy);
        }
    }
    let copy = match fsio::entry(&folder.join(&usual)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => usual,
        Err(error) => return Err(error),
        Ok(_) => format!("{stem}-{}.json", fsio::random_hex(SUFFIX_BYTES)),
    };
    publish_copy(root, &copy, bytes)?;
    Ok(copy)
}

/// Keeps a copy of the unsaved changes `drafts` of `document` and returns its place. By then the copy is
/// durable and the list names it for the next Save. After an error `drafts` stays the only sure copy.
pub(crate) fn keep_changes(
    root: &Path,
    document: &str,
    name: &str,
    drafts: &Path,
) -> io::Result<PathBuf> {
    let copy = keep_copy(root, document, name, &std::fs::read(drafts)?)?;
    let place = dir(root).join(&copy);
    change(root, |left| {
        let documents = root.join(DOCUMENTS_DIR);
        let present = |id: &str| !matches!(documents.join(id).try_exists(), Ok(false));
        left.unsaved.retain(|id, _| present(id));
        left.additional_unsaved.retain(|id, _| present(id));
        left.owe(document, copy);
    })?;
    Ok(place)
}

/// The first successful Save names every kept copy again, even after its startup notice was closed.
pub(crate) fn name_again(root: &Path, document: &str) -> io::Result<Vec<PathBuf>> {
    let mut copies = Vec::new();
    let recorded = change(root, |left| {
        for name in left.take_unsaved(document) {
            if matches!(durable_copy(root, &name, None), Ok(true)) {
                left.told_windows.remove(&name);
                copies.push(dir(root).join(name));
            } else {
                left.owe(document, name);
            }
        }
    });
    // A failed acknowledgement can repeat a notice, but must not hide it on this Save.
    if let Err(error) = recorded {
        if copies.is_empty() {
            return Err(error);
        }
        log::warn!("Cannot record which recovery copies were named: {error}");
    }
    Ok(copies)
}

/// The reader closed the notice of `copy`, a file of the folder.
pub(crate) fn seen(copy: &Path) -> io::Result<()> {
    let (Some(root), Some(name)) = (copy.parent().and_then(Path::parent), copy.file_name()) else {
        return Ok(());
    };
    change(root, |left| {
        left.told_windows
            .insert(name.to_string_lossy().into_owned());
    })
}

/// The reader wants to hear no more of `folder`, a document whose manifest is not there. It stays.
pub(crate) fn settle(folder: &Path) -> io::Result<()> {
    let (Some(root), Some(id)) = (
        folder.parent().and_then(Path::parent),
        folder.file_name().and_then(|name| name.to_str()),
    ) else {
        return Ok(());
    };
    change(root, |left| {
        left.documents.insert(id.to_owned(), Notice::Settled);
    })
}

/// The text for `folder`, a document whose manifest is not there.
pub(crate) fn unproved_notice(strings: &Strings, folder: &Path) -> String {
    let key = if is_exposed(folder) {
        "errors.workspace.documentExposed"
    } else {
        "errors.workspace.documentLeftOut"
    };
    notice(strings, key, folder)
}

/// The text `key` with the place of what it names.
pub(crate) fn notice(strings: &Strings, key: &'static str, place: &Path) -> String {
    strings
        .text(key)
        .replace("{path}", &format!("\u{2068}{}\u{2069}", place.display()))
}

/// What the reader has not been told yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Untold {
    missing_drafts: BTreeSet<PathBuf>,
    documents: Vec<String>,
    /// The files of the folder: window records and checked copies of unsaved changes.
    files: Vec<String>,
    /// Copies of unsaved changes that exist on disk, but could not be checked right now.
    unchecked_copies: Vec<String>,
    folders: Vec<String>,
    originals: Vec<String>,
    publishes: Vec<String>,
    /// Damaged lists of kept originals.
    lists: Vec<PathBuf>,
}

/// The entries nobody was told about, without those whose place is missing. An interrupted start can
/// name one.
fn due(entries: BTreeMap<String, Notice>, place: impl Fn(&str) -> PathBuf) -> Vec<String> {
    entries
        .into_iter()
        .filter(|(name, notice)| {
            let found = place(name).symlink_metadata();
            *notice == Notice::Due && !found.is_err_and(|error| fsio::is_missing(&error))
        })
        .map(|(name, _)| name)
        .collect()
}

/// `due` for documents. One that the old app would delete is told at every start, also after the reader
/// wanted to hear no more of it.
fn due_documents(root: &Path, mut documents: BTreeMap<String, Notice>) -> Vec<String> {
    for (id, notice) in &mut documents {
        if is_exposed(&document_place(root, id)) {
            *notice = Notice::Due;
        }
    }
    due(documents, |id| document_place(root, id))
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
    for store in stores_aside(root).unwrap_or_default() {
        untold.folders.push(listed_name(root, &store));
    }
    untold
}

fn listed(root: &Path) -> io::Result<Untold> {
    let left = load(root)?;
    let mut files = Vec::new();
    let mut unchecked_copies = Vec::new();
    for name in fsio::list(&dir(root))? {
        if !name.ends_with(".json") || name == FILE_NAME || left.told_windows.contains(&name) {
            continue;
        }
        if !name.contains(CHANGES) {
            files.push(name);
            continue;
        }
        match durable_copy(root, &name, None) {
            Ok(true) => files.push(name),
            Ok(false) => {}
            Err(_) => unchecked_copies.push(name),
        }
    }
    Ok(Untold {
        missing_drafts: left.missing_drafts,
        files,
        unchecked_copies,
        publishes: due(left.publishes, |_| root.to_owned()),
        lists: Vec::new(),
        documents: due_documents(root, left.documents),
        folders: due(left.folders, |name| above(root).join(name)),
        originals: due(left.originals, |name| original_place(root, name)),
    })
}

/// Retries the durability check for recovery copies that could not be checked at start.
/// Returns `(checked, still_unchecked)`. Copies that were already dismissed, removed, or
/// replaced by a non-regular entry are dropped from both groups.
pub(crate) fn verify_copies(root: &Path, copies: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(left) = load(root) else {
        return (Vec::new(), copies.to_vec());
    };
    let folder = dir(root);
    let mut checked = Vec::new();
    let mut still_unchecked = Vec::new();
    for copy in copies {
        let Some(name) = copy.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if copy.parent() != Some(folder.as_path()) || left.told_windows.contains(name) {
            continue;
        }
        match durable_copy(root, name, None) {
            Ok(true) => checked.push(copy.clone()),
            Ok(false) => {}
            Err(_) => still_unchecked.push(copy.clone()),
        }
    }
    (checked, still_unchecked)
}

impl Untold {
    /// With what `keep` could not record.
    pub(crate) fn with(mut self, unrecorded: Untold) -> Self {
        for (names, more) in [
            (&mut self.documents, unrecorded.documents),
            (&mut self.folders, unrecorded.folders),
            (&mut self.publishes, unrecorded.publishes),
        ] {
            for name in more {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        self
    }

    /// Adds the damaged lists of kept originals in `profile`, which a start or a Save set aside there.
    pub(crate) fn with_lists(mut self, root: &Path, profile: &Path) -> Self {
        let told = load(root).unwrap_or_default().told_lists;
        let mut names = fsio::list(profile).unwrap_or_default();
        names.retain(|name| kept_notices::is_aside(name) && !told.contains(name));
        names.sort();
        self.lists
            .extend(names.into_iter().map(|name| profile.join(name)));
        self
    }

    /// Takes out the checked copies of unsaved changes, whose notice the reader has to close.
    pub(crate) fn take_copies(&mut self, root: &Path) -> Vec<PathBuf> {
        self.files
            .extract_if(.., |name| name.contains(CHANGES))
            .map(|name| dir(root).join(name))
            .collect()
    }

    /// Takes out the copies of unsaved changes that exist on disk, but could not be checked now.
    pub(crate) fn take_unchecked_copies(&mut self, root: &Path) -> Vec<PathBuf> {
        std::mem::take(&mut self.unchecked_copies)
            .into_iter()
            .map(|name| dir(root).join(name))
            .collect()
    }

    /// Takes out the folders of documents whose manifest is not there, which stay due until the reader
    /// settles them.
    pub(crate) fn take_unproved(&mut self, root: &Path) -> Vec<PathBuf> {
        let documents = root.join(DOCUMENTS_DIR);
        self.documents
            .extract_if(.., |id| {
                manifest::is_store_id(id) && inspection::is_unproved(&documents.join(id))
            })
            .map(|id| documents.join(id))
            .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.missing_drafts.is_empty()
            && self.documents.is_empty()
            && self.files.is_empty()
            && self.unchecked_copies.is_empty()
            && self.folders.is_empty()
            && self.originals.is_empty()
            && self.publishes.is_empty()
            && self.lists.is_empty()
    }

    pub(crate) fn notices(&self, root: &Path, strings: &Strings) -> Vec<String> {
        let text = |key, path: PathBuf| notice(strings, key, &path);
        let documents = self
            .documents
            .iter()
            .map(|id| unproved_notice(strings, &document_place(root, id)));
        let files = self.files.iter().map(|name| {
            let key = if name.contains(CHANGES) {
                "errors.workspace.changesLeftOut"
            } else {
                "errors.workspace.windowLeftOut"
            };
            text(key, dir(root).join(name))
        });
        let unchecked_copies = self.unchecked_copies.iter().map(|name| {
            text(
                "errors.workspace.changesLeftOutUnchecked",
                dir(root).join(name),
            )
        });
        let folders = self.folders.iter().map(|name| {
            let key = if Path::new(name).is_absolute() {
                "errors.workspace.storeLeftOut"
            } else if name.contains(REPLACED) {
                "errors.workspace.windowLeftOut"
            } else {
                "errors.workspace.folderLeftOut"
            };
            text(key, above(root).join(name))
        });
        let originals = self.originals.iter().map(|name| {
            text(
                "errors.workspace.protectionLeftOut",
                original_place(root, name),
            )
        });
        let publishes = self.publishes.iter().map(|publish| {
            let destination = publish.lines().next().unwrap_or_default();
            let folder = Path::new(destination).parent().unwrap_or(Path::new(""));
            let folder = shown(&folder.to_string_lossy()).into_owned();
            text("errors.workspace.versionLeftBehind", folder.into())
        });
        let lists = self
            .lists
            .iter()
            .map(|list| text("errors.workspace.keptOriginalsLeftOut", list.clone()));
        let missing = self.missing_drafts.iter().map(|path| {
            text(
                "errors.workspace.earlierDraftMissing",
                root.join(DOCUMENTS_DIR).join(path),
            )
        });
        folders
            .chain(missing)
            .chain(documents)
            .chain(files)
            .chain(unchecked_copies)
            .chain(originals)
            .chain(publishes)
            .chain(lists)
            .collect()
    }

    /// Called once the notices are on screen.
    pub(crate) fn told(self, root: &Path) -> io::Result<()> {
        change(root, |left| {
            for id in self.documents {
                // A new entry would keep a document that is only refused now out of every session.
                if let Some(notice) = left.documents.get_mut(&id) {
                    *notice = Notice::Settled;
                }
            }
            for path in self.missing_drafts {
                left.missing_drafts.remove(&path);
            }
            left.told_windows.extend(self.files);
            for name in self.folders {
                // Another store that cannot be read is named at every start, and once more when it can.
                let store = Path::new(&name);
                if store.is_absolute() && super::last_work(store).is_err() {
                    continue;
                }
                left.folders.insert(name, Notice::Settled);
            }
            for name in self.originals {
                left.originals.insert(name, Notice::Settled);
            }
            for publish in self.publishes {
                left.publishes.insert(publish, Notice::Settled);
            }
            let lists = self.lists.iter().filter_map(|list| list.file_name());
            left.told_lists
                .extend(lists.map(|name| name.to_string_lossy().into_owned()));
        })
    }
}
