//! Validate the whole store before DocumentDirectory::open may truncate an
//! append, retire an orphan, or settle an interrupted publication. A document
//! that fails is refused alone: the session opens without touching its files.
use super::left_out::{self, Notice};
use crate::{
    pilot_edit::recovery,
    store::{
        drill, fsio,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME, PendingPublish},
        meanwhile, publication, reach, replace, signed, witness,
    },
    workspace::checkpoint::{Stored, WORKSPACES_DIR},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// The waits between the reads of something that does not open, about two seconds for a whole start.
const WAITS_MS: [u64; 6] = [100, 200, 300, 400, 500, 500];

/// A disk or a virus scanner can refuse one read and allow the next. Nothing is set aside before
/// these waits are used up.
pub(super) struct Patience(std::array::IntoIter<u64, { WAITS_MS.len() }>);

impl Default for Patience {
    fn default() -> Self {
        Self(WAITS_MS.into_iter())
    }
}

impl Patience {
    pub fn read<T>(&mut self, mut read: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        loop {
            match read() {
                Err(error) if can_pass(&error) => match self.0.next() {
                    Some(wait) => {
                        #[cfg(test)]
                        if super::tests::record_store_wait(wait) {
                            continue;
                        }
                        std::thread::sleep(Duration::from_millis(wait));
                    }
                    None => return Err(error),
                },
                result => return result,
            }
        }
    }
}

/// Damaged content and an entry of the wrong kind are the same at the next read.
fn can_pass(error: &io::Error) -> bool {
    !fsio::is_missing(error)
        && !matches!(
            error.kind(),
            io::ErrorKind::InvalidInput
                | io::ErrorKind::InvalidData
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::NotADirectory
                | io::ErrorKind::IsADirectory
        )
}

pub(super) struct Checked {
    pub documents: BTreeSet<String>,
    originals: Vec<String>,
    shown: Vec<PathBuf>,
    pub first: Option<(i64, Option<crate::shell::placement::Placement>)>,
    pub checkpoints: usize,
    pub write_budget: u64,
    /// Documents this session must not open, by id.
    pub refused: BTreeSet<String>,
    /// Documents whose PDF has another size or time than their drafts were made on.
    pub changed: BTreeSet<String>,
    /// Documents without a manifest that no cleanup may take. `Notice::Due` names an unproved one.
    pub left_out: BTreeMap<String, Notice>,
    /// Window records that cannot be read.
    pub unread_windows: Vec<PathBuf>,
    /// Folders of the store that cannot be read, or the store itself.
    pub unread_folders: Vec<PathBuf>,
    /// Folders set aside earlier that did not return, or not whole (`left_out::take_back`).
    pub still_aside: Vec<PathBuf>,
    /// Documents whose signed-original record cannot be read, and the original each one protects.
    pub unread_originals: BTreeMap<String, PathBuf>,
    /// The publishes of each document to a place that cannot be told, which may have left a version of the file.
    pub publishes: BTreeMap<String, Vec<String>>,
    /// Document directories without a manifest.
    pub unclaimed: BTreeSet<String>,
    /// Documents a window names.
    pub named: BTreeSet<String>,
    /// What is left of the waits of this start.
    pub patience: Patience,
}

impl Checked {
    /// Keeps every directory without a manifest from cleanup, without a notice.
    pub fn settle_unclaimed(&mut self) {
        for id in &self.unclaimed {
            self.left_out.entry(id.clone()).or_insert(Notice::Settled);
        }
    }
}

/// The names in `dir` that can be records, and those of folders the app did not make. A file from
/// outside the app (`.DS_Store`) is only skipped.
fn records(dir: &Path, is_record: impl Fn(&str) -> bool) -> io::Result<(Vec<String>, Vec<String>)> {
    fsio::assert_no_symlink(dir)?;
    let mut records = Vec::new();
    let mut folders = Vec::new();
    for name in fsio::list(dir)? {
        if is_record(&name) {
            records.push(name);
            continue;
        }
        if interrupted_write(&name).is_none() {
            stderr_line!("evb-viewer-next: recovery skips an entry it does not know: {name:?}");
        }
        if !dir
            .join(&name)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
        {
            folders.push(name);
        }
    }
    Ok((records, folders))
}

fn is_json_record(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(manifest::is_store_id)
}

/// Whether a document directory has work whose manifest is not there. A network or synced folder can show
/// the files before their manifest, and until it is back nothing says whether the reader's file has them.
pub(in crate::store) fn is_unproved(dir: &Path) -> bool {
    !manifest::is_in(dir).unwrap_or(true) && !matches!(is_without_work(dir), Ok(true))
}

/// Whether a directory without a manifest holds a revision or a draft.
pub(super) fn holds_work(dir: &Path) -> io::Result<bool> {
    Ok(fsio::list(dir)?.iter().any(|name| {
        let base = interrupted_write(name).unwrap_or(name);
        manifest::is_revision_file(base) || manifest::is_drafts_file(base)
    }))
}

/// Whether this version writes files of that name into a document directory.
fn is_known_file(name: &str) -> bool {
    let base = interrupted_write(name).unwrap_or(name);
    base == MANIFEST_NAME || manifest::is_revision_file(base) || manifest::is_drafts_file(base)
}

/// Whether a document directory holds nothing that its file lacks. One that cannot be read is an error, and a
/// file this version does not know can be work of a later one.
pub(super) fn is_without_work(dir: &Path) -> io::Result<bool> {
    if !dir.symlink_metadata()?.is_dir() {
        return Ok(false);
    }
    let mut names = files(dir)?;
    names.retain(|name| name != ".DS_Store");
    if !names.iter().all(|name| is_known_file(name)) {
        return Ok(false);
    }
    if !manifest::is_in(dir)? {
        return Ok(!holds_work(dir)?);
    }
    let manifest = manifest_of(dir)?.manifest;
    Ok(manifest.is_unedited_prepared_open()
        || (!manifest.is_dirty()
            && manifest.destination.is_some()
            && manifest.taken_file().is_none()))
}

/// Whether a document directory without unsaved work can hold the only version the reader saved: its file is
/// not there, for example on a drive that was unplugged, or is not proved to have the same bytes. Another
/// program can put back another file with the size and time of the saved one.
pub(super) fn is_only_copy(dir: &Path) -> io::Result<bool> {
    if !manifest::is_in(dir)? {
        return Ok(false);
    }
    let manifest = manifest_of(dir)?.manifest;
    // The copy an open made of its own is the reader's version once it was saved.
    let is_saved_open =
        !manifest.is_dirty() && manifest.current.as_ref().is_some_and(|r| r.open_only);
    if manifest.has_no_user_edits() && !is_saved_open {
        return Ok(false);
    }
    let Some(destination) = manifest.destination.as_deref().map(PathBuf::from) else {
        return Ok(true);
    };
    let (dir, file) = (dir.to_owned(), destination.clone());
    // Nothing tells what the file of a silent drive has.
    reach::work(&[destination], move || {
        is_out_of_reach(&dir, &manifest, &file)
    })
    .unwrap_or(Ok(true))
}

/// Whether `destination` cannot be read, or may have other bytes than the document in `dir`.
fn is_out_of_reach(
    dir: &Path,
    manifest: &manifest::Manifest,
    destination: &Path,
) -> io::Result<bool> {
    // A file that cannot be read is as far away as a missing one.
    let Some(saved) = &manifest.current else {
        // The file itself was the last version, and only its witness is known here.
        let baseline = manifest.baseline.as_deref();
        let content = baseline.and_then(witness::content_fact).is_some();
        let fact = witness::file_witness(destination, content).unwrap_or(None);
        return Ok(!witness::same(fact.as_deref(), baseline)
            && !witness::same_version(fact.as_deref(), baseline));
    };
    let private = dir.join(&saved.file);
    let is_same = witness::read_unchanged(destination, |file, length| {
        Ok(length == saved.length && witness::same_as_file(&private, file, length)?)
    });
    Ok(!matches!(is_same, Ok(Some(true))))
}

pub(super) fn window(path: &Path) -> io::Result<(Stored, u64)> {
    let bytes = read(path)?;
    let stored = Stored::record(&bytes).map_err(fsio::invalid)?;
    Ok((stored, bytes.len() as u64))
}

fn files(dir: &Path) -> io::Result<Vec<String>> {
    fsio::assert_no_symlink(dir)?;
    let names = fsio::list(dir)?;
    for name in &names {
        let path = dir.join(name);
        fsio::assert_no_symlink(&path)?;
        if !path.symlink_metadata()?.is_file() {
            return Err(fsio::invalid("unexpected entry in the document store"));
        }
    }
    Ok(names)
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    // A device or named pipe must
    // never enter a JSON reader or an external content check.
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > fsio::max_record() {
        return Err(fsio::invalid("invalid document store record"));
    }
    fs::read(path)
}

/// The manifest as the next open takes it (`meanwhile::read_manifest`), read with this pass's bounds.
fn manifest_of(dir: &Path) -> io::Result<meanwhile::Adopted> {
    let bytes = read(&dir.join(MANIFEST_NAME))?;
    let manifest = manifest::decode_bytes(&bytes).map_err(fsio::invalid)?;
    let adopted = meanwhile::adopted(dir, &fsio::list(dir)?, &manifest)?;
    Ok(adopted.unwrap_or(meanwhile::Adopted {
        manifest,
        drafts: None,
    }))
}

pub(super) fn interrupted_write(name: &str) -> Option<&str> {
    let (base, uuid) = name.strip_suffix(".tmp")?.rsplit_once('.')?;
    (uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then_some(base)
}

fn external(path: &Path) -> io::Result<Option<u64>> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(fsio::invalid("invalid document reference"));
    }
    fsio::assert_no_symlink(path)?;
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => Err(fsio::invalid("document reference is not a file")),
        Err(error) if fsio::is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether nothing of the document in `dir` can be shown before the drive of its file answers.
pub(crate) fn waits_for_drive(dir: &Path) -> bool {
    let manifest = read(&dir.join(MANIFEST_NAME))
        .ok()
        .and_then(|bytes| manifest::decode_bytes(&bytes).ok());
    let Some(manifest) = manifest else {
        return false;
    };
    let destination = manifest.destination.as_deref().map(Path::new);
    if !destination.is_some_and(reach::is_known_silent) {
        return false;
    }
    let is_here = manifest.current.is_some() || taken_copy(dir, &manifest).is_some();
    // Before such a repaired copy opens, its original is looked at, to protect it.
    let is_protected = || {
        let root = dir.parent().and_then(Path::parent);
        let id = dir.file_name().and_then(|name| name.to_str());
        root.zip(id)
            .is_some_and(|(root, id)| signed::read(root, id).is_some())
    };
    !is_here || manifest.pages_missing() && !is_protected()
}

/// The original of a document, which this pass only reads. The predecessor keeps the path as the user
/// opened it, so a folder on the way can be a link. Where it cannot be reached the work still opens; a
/// Save goes to the resolved path (`DocumentDirectory::open`) and refuses a link there.
fn original(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(fsio::invalid("invalid document reference"));
    }
    if reach::is_known_silent(path) {
        return Ok(());
    }
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() => Err(fsio::invalid("document reference is not a file")),
        _ => Ok(()),
    }
}

fn publication_files(record: &PendingPublish) -> io::Result<()> {
    let destination = Path::new(&record.destination);
    // The save stays unsettled until its drive answers.
    if reach::is_known_silent(destination) {
        return Ok(());
    }
    external(destination)?;
    let displaced = publication::displaced_path(destination);
    if !(record.is_owed() && reach::is_known_silent(&displaced)) {
        external(&displaced)?;
    }
    external(&replace::journal_path(destination))?;
    replace::inspect_journal(destination)?;
    if let Some(temp) = record.temp.as_deref().map(Path::new) {
        if !publication::owns_temp(record, temp) {
            return Err(fsio::invalid(
                "staging file does not belong to this publication",
            ));
        }
        if record.is_owed() && !publication::owns_source(record, temp) {
            if !reach::is_known_silent(temp)
                && let Err(error) = external(temp)
            {
                log::warn!(
                    "recovery of an earlier version is deferred because its visible name is unavailable: {error}"
                );
            }
        } else if !(record.is_owed() && reach::is_known_silent(temp)) {
            external(temp)?;
        }
    }
    if let Some((from, _)) = record.kept_from() {
        let from = Path::new(from);
        if !publication::owns_source(record, from) {
            return Err(fsio::invalid(
                "kept version source does not belong to this publication",
            ));
        }
        if !(record.is_owed() && reach::is_known_silent(from)) {
            external(from)?;
        }
    }
    Ok(())
}

fn pending_paths(manifest: &manifest::Manifest) -> impl Iterator<Item = PathBuf> + '_ {
    manifest
        .pending_publish
        .iter()
        .chain(manifest.unsettled.iter().flatten())
        .flat_map(|record| {
            std::iter::once(Path::new(&record.destination))
                .chain(publication::owed_files(record).into_iter().flatten())
        })
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
}

/// The user's files that the document in `dir` belongs to, for a look at their drives before anything
/// here reads them. A manifest that cannot be read names none.
pub(super) fn destinations(dir: &Path) -> Vec<PathBuf> {
    let Some(manifest) = read(&dir.join(MANIFEST_NAME))
        .ok()
        .and_then(|bytes| manifest::decode_bytes(&bytes).ok())
    else {
        return Vec::new();
    };
    manifest
        .destination
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .chain(pending_paths(&manifest))
        .collect()
}

/// The user's files whose bytes startup recovery actually needs to read for document `id`.
/// Reads only local store records so no user drive is touched before `reach::silent_with_reads`.
fn bytes_needed(root: &Path, id: &str) -> Vec<PathBuf> {
    let dir = root.join(DOCUMENTS_DIR).join(id);
    let manifest = manifest_of(&dir)
        .map(|adopted| adopted.manifest)
        .or_else(|_| {
            read(&dir.join(MANIFEST_NAME))
                .and_then(|bytes| manifest::decode_bytes(&bytes).map_err(fsio::invalid))
        });
    let Ok(manifest) = manifest else {
        return Vec::new();
    };
    let mut needed: Vec<PathBuf> = pending_paths(&manifest).collect();
    let has_local_copy = manifest.current.is_some() || taken_copy(&dir, &manifest).is_some();
    let needs_protection = manifest.pages_missing() && signed::read(root, id).is_none();
    if (!has_local_copy || needs_protection)
        && let Some(destination) = manifest.destination.as_deref().map(PathBuf::from)
        && destination.is_absolute()
    {
        needed.push(destination);
    }
    needed
}

/// The whole copy of the opened bytes that a takeover left without its commit. The next one uses it, so the
/// file it was made of can be gone or have other bytes.
fn taken_copy(dir: &Path, manifest: &manifest::Manifest) -> Option<PathBuf> {
    let (content, _) = manifest.being_taken().filter(|(_, opened)| *opened)?;
    let path = dir.join(manifest.taken_file()?);
    let length = path.metadata().ok()?.len();
    (witness::content_of_path(&path, length).ok()? == content).then_some(path)
}

fn revisions(dir: &Path, manifest: &manifest::Manifest) -> io::Result<()> {
    let mut files = BTreeMap::<&str, Vec<_>>::new();
    for revision in manifest
        .current
        .iter()
        .chain(manifest.history.iter().filter_map(|r| r.as_file()))
    {
        files.entry(&revision.file).or_default().push(revision);
    }
    for (name, revisions) in files {
        let path = dir.join(name);
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || revisions.iter().any(|r| meta.len() < r.length) {
            return Err(fsio::invalid("incomplete working revision"));
        }
        // A file-v2 fact describes the destination, not this private file.
        let mut prefixes: Vec<_> = revisions
            .iter()
            .filter_map(|r| {
                let content = witness::content_fact(r.witness.as_deref()?)?;
                Some((r.length, content))
            })
            .collect();
        if !witness::matches_prefixes(&path, &mut prefixes)? {
            return Err(fsio::invalid("working revision content changed"));
        }
    }
    Ok(())
}

/// Whether the PDF its drafts were made on is still there, as far as size and time tell. Only
/// `PilotEdit::recover` decides whether they fit another one; when they do not, it leaves the directory as it is.
/// What needs a drive that does not answer is not judged.
pub(super) fn document(dir: &Path) -> io::Result<bool> {
    let names = files(dir)?;
    for name in &names {
        if !is_known_file(name) {
            return Err(fsio::invalid("unrecognized working copy file"));
        }
    }
    if !manifest::is_in(dir)? {
        // A create can die before its first manifest, after its first revision.
        // Nothing claims this directory, and recovery skips it.
        return Ok(true);
    }
    let meanwhile::Adopted { manifest, drafts } = manifest_of(dir)?;
    revisions(dir, &manifest)?;
    let destination = manifest.destination.as_deref().map(Path::new);
    if let Some(path) = destination {
        original(path)?;
    }
    for record in manifest
        .pending_publish
        .iter()
        .chain(manifest.unsettled.iter().flatten())
    {
        publication_files(record)?;
    }
    if let Some(name) = manifest.drafts.as_deref() {
        let drafts = match drafts {
            Some(drafts) => drafts,
            None => crate::bounded_json::from_slice(&read(&dir.join(name))?)?,
        };
        let current = manifest.current.as_ref();
        let copy = taken_copy(dir, &manifest);
        if current.is_none() && copy.is_none() {
            let path = destination.ok_or_else(|| fsio::invalid("draft has no source"))?;
            if reach::is_known_silent(path) {
                return Ok(true);
            }
            // Reading all of it could hold up the first window, so nothing is compared here.
            fs::File::open(path)?;
            let fact = witness::path_fact(path)?;
            if !witness::same_version(fact.as_deref(), manifest.baseline.as_deref()) {
                // Its pages say nothing about the drafts.
                return Ok(false);
            }
        }
        let view = current.map(|revision| dir.join(&revision.file)).or(copy);
        let view = view
            .as_deref()
            .or(destination)
            .ok_or_else(|| fsio::invalid("draft has no working copy"))?;
        recovery::decode(&drafts, dir, &manifest, "unclaimed", recovery::pages(view))
            .map_err(fsio::invalid)?;
    }
    Ok(true)
}

/// The file a document protects with its signed-original record.
fn protected_original(dir: &Path) -> io::Result<PathBuf> {
    manifest::decode_bytes(&read(&dir.join(MANIFEST_NAME))?)
        .map_err(fsio::invalid)?
        .destination
        .map(PathBuf::from)
        .ok_or_else(|| fsio::invalid("a protected document names no original"))
}

/// Only reads. Whatever cannot be read is named in the result and never stops the start.
pub(super) fn inspect(root: &Path) -> Checked {
    local(root).on_drives(root)
}

/// Classify the local records before a start can end or ask a user's drive anything.
pub(super) fn local(root: &Path) -> Checked {
    let mut checked = Checked {
        documents: BTreeSet::new(),
        originals: Vec::new(),
        shown: Vec::new(),
        first: None,
        checkpoints: 0,
        write_budget: 2 * 4096,
        refused: BTreeSet::new(),
        changed: BTreeSet::new(),
        left_out: BTreeMap::new(),
        unread_windows: Vec::new(),
        unread_folders: Vec::new(),
        still_aside: Vec::new(),
        unread_originals: BTreeMap::new(),
        publishes: BTreeMap::new(),
        unclaimed: BTreeSet::new(),
        named: BTreeSet::new(),
        patience: Patience::default(),
    };
    let listed = checked.patience.read(|| {
        drill::point("store-read")?;
        fsio::list(root)
    });
    if let Err(error) = listed {
        stderr_line!("evb-viewer-next: the document store cannot be read: {error}");
        checked.unread_folders.push(root.to_owned());
        return checked;
    }
    let mut folder = |name: &str, is_record: fn(&str) -> bool| {
        let dir = root.join(name);
        let read = checked.patience.read(|| {
            drill::point("store-folder-read")?;
            records(&dir, is_record)
        });
        read.unwrap_or_else(|error| {
            stderr_line!("evb-viewer-next: the folder {name} cannot be read: {error}");
            checked.unread_folders.push(dir);
            Default::default()
        })
    };
    let (candidates, strangers) = folder(DOCUMENTS_DIR, manifest::is_store_id);
    let (originals, _) = folder(signed::DIR, is_json_record);
    let (windows, _) = folder(WORKSPACES_DIR, is_json_record);

    let documents = root.join(DOCUMENTS_DIR);
    // A folder of an unknown name can hold work of a later version.
    for name in strangers {
        checked.left_out.insert(name, Notice::Due);
    }
    checked.originals = originals;
    for id in candidates {
        let dir = documents.join(&id);
        // Work lives in directories only.
        if dir.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            stderr_line!("evb-viewer-next: recovery skips a file it does not know: {id:?}");
            continue;
        }
        // A directory that cannot be read can have a manifest.
        if manifest::is_in(&dir).unwrap_or(true) {
            checked.documents.insert(id);
        } else {
            // Check its local entries before rollback protection can add an empty manifest.
            if let Err(error) = document(&dir) {
                stderr_line!("evb-viewer-next: recovery leaves document {id} as it is: {error}");
                checked.refused.insert(id.clone());
            }
            // Its window can be closed already, so it is named whether or not a window names it.
            if is_unproved(&dir) {
                stderr_line!("evb-viewer-next: document {id} has no manifest and stays as it is");
                checked.left_out.insert(id.clone(), Notice::Due);
            }
            checked.unclaimed.insert(id);
        }
    }
    for name in windows {
        let path = root.join(WORKSPACES_DIR).join(&name);
        let read = checked.patience.read(|| {
            drill::point("store-record-read")?;
            window(&path)
        });
        let (stored, bytes) = match read {
            Ok(found) => found,
            Err(error) => {
                stderr_line!("evb-viewer-next: window record {name} is set aside: {error}");
                checked.unread_windows.push(path);
                continue;
            }
        };
        checked.shown.extend(stored.sources());
        let at = stored.workspace.captured_at;
        if checked.first.as_ref().is_none_or(|(first, _)| at < *first) {
            checked.first = Some((at, stored.workspace.native_placement));
        }
        checked.named.extend(stored.directories.values().cloned());
        // The old app removes a discarded document before it rewrites the window record, or only
        // its manifest while a reader holds the directory. Neither holds unsaved work for it.
        for id in stored
            .directories
            .values()
            .filter(|id| !checked.documents.contains(*id))
        {
            if !checked.unclaimed.contains(id) {
                stderr_line!("evb-viewer-next: a window names document {id}, which is gone");
                continue;
            }
            checked
                .left_out
                .entry(id.clone())
                .or_insert(Notice::Settled);
        }
        checked.checkpoints += 1;
        checked.write_budget = checked.write_budget.saturating_add(bytes + 4096);
    }
    if !checked.unread_windows.is_empty()
        || checked.unread_folders.contains(&root.join(WORKSPACES_DIR))
    {
        // A record that cannot be read may name any of these. Nothing says that one was open.
        checked.settle_unclaimed();
    }
    checked
}

impl Checked {
    /// One wait shared by the documents and the files their tabs only show.
    pub(super) fn on_drives(mut self, root: &Path) -> Self {
        let documents = root.join(DOCUMENTS_DIR);
        let files: BTreeMap<_, _> = self
            .documents
            .iter()
            .map(|id| (id.clone(), destinations(&documents.join(id))))
            .collect();
        let read_bytes = files.keys().flat_map(|id| bytes_needed(root, id));
        reach::silent_with_reads(
            files
                .values()
                .flatten()
                .cloned()
                .chain(self.shown.drain(..)),
            read_bytes,
        );
        for (id, files) in files {
            let dir = documents.join(&id);
            let found = {
                let dir = dir.clone();
                reach::without_silent(&files, move || document(&dir))
            };
            match found {
                Ok(true) => {}
                Ok(false) => {
                    self.changed.insert(id.clone());
                }
                Err(error) => {
                    stderr_line!(
                        "evb-viewer-next: recovery leaves document {id} as it is: {error}"
                    );
                    self.refused.insert(id.clone());
                }
            }
            let publishes = read(&dir.join(MANIFEST_NAME))
                .map(|bytes| manifest::unplaced_publishes(&bytes))
                .unwrap_or_default();
            for (destination, temp) in publishes {
                if publication::may_have_left(&destination, temp.as_deref()) {
                    let publish = left_out::publish(&destination, temp.as_deref());
                    self.publishes.entry(id.clone()).or_default().push(publish);
                }
            }
        }
        if self.unread_folders.contains(&root.join(signed::DIR)) {
            // Any of them can stand for a signed original that Save must not replace.
            self.refused.extend(self.documents.iter().cloned());
        }
        for name in self.originals.drain(..) {
            let id = name.strip_suffix(".json").unwrap_or(&name);
            let path = root.join(signed::DIR).join(&name);
            let bytes = self.patience.read(|| {
                drill::point("store-record-read")?;
                read(&path)
            });
            let readable = bytes.is_ok()
                && fsio::assert_no_symlink(&path).is_ok()
                && signed::read(root, id)
                    .is_some_and(|protected| Path::new(&protected.raw_path).is_absolute());
            // Without a document that opens, the record protects nothing.
            if readable || !self.documents.contains(id) || self.refused.contains(id) {
                continue;
            }
            stderr_line!("evb-viewer-next: the signed original record of {id} cannot be read");
            match protected_original(&documents.join(id)) {
                Ok(original) => {
                    self.unread_originals.insert(id.to_owned(), original);
                }
                Err(error) => {
                    stderr_line!(
                        "evb-viewer-next: recovery leaves document {id} as it is: {error}"
                    );
                    self.refused.insert(id.to_owned());
                }
            }
        }

        self
    }
}

#[cfg(test)]
mod revision_tests;
