//! Validate the whole store before DocumentDirectory::open may truncate an
//! append, retire an orphan, or settle an interrupted publication. A document
//! that fails is refused alone: the session opens without touching its files.
use crate::{
    pilot_edit::recovery,
    store::{
        fsio,
        manifest::{self, DOCUMENTS_DIR, MANIFEST_NAME, PendingPublish},
        publication, replace, signed, witness,
    },
    workspace::checkpoint::{Stored, WORKSPACES_DIR},
};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

pub(super) struct Checked {
    pub documents: usize,
    pub checkpoints: usize,
    pub write_budget: u64,
    /// Documents this session must not open, by id.
    pub refused: BTreeSet<String>,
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
    // Same upper bound as --inspect-profile. A device or named pipe must
    // never enter a JSON reader or an external content check.
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 512 * 1024 * 1024 {
        return Err(fsio::invalid("invalid document store record"));
    }
    fs::read(path)
}

fn interrupted_write(name: &str) -> Option<&str> {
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

fn publication_files(record: &PendingPublish) -> io::Result<()> {
    let destination = Path::new(&record.destination);
    external(destination)?;
    external(&publication::displaced_path(destination))?;
    external(&replace::journal_path(destination))?;
    replace::inspect_journal(destination)?;
    if let Some(temp) = record.temp.as_deref().map(Path::new) {
        if temp.parent() != destination.parent()
            || !temp
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(replace::is_sibling_temp_name)
        {
            return Err(fsio::invalid(
                "staging file does not belong to this publication",
            ));
        }
        external(temp)?;
    }
    Ok(())
}

fn document(dir: &Path) -> io::Result<()> {
    let names = files(dir)?;
    for name in &names {
        let base = interrupted_write(name).unwrap_or(name);
        if base != MANIFEST_NAME
            && !manifest::is_revision_file(base)
            && !manifest::is_drafts_file(base)
        {
            return Err(fsio::invalid("unrecognized working copy file"));
        }
    }
    if !names.iter().any(|name| name == MANIFEST_NAME) {
        // A create can die before its first manifest, after its first revision.
        // Nothing claims this directory, and recovery skips it.
        return Ok(());
    }
    let manifest =
        manifest::decode_bytes(&read(&dir.join(MANIFEST_NAME))?).map_err(fsio::invalid)?;
    for revision in manifest
        .current
        .iter()
        .chain(manifest.history.iter().filter_map(|r| r.as_file()))
    {
        let path = dir.join(&revision.file);
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.len() < revision.length {
            return Err(fsio::invalid("incomplete working revision"));
        }
        // A longer file can hold the redo prefix or an uncommitted append.
        // Hash the committed prefix only. A file-v2 fact on a revision
        // describes its destination and cannot identify this private inode.
        if let Some(expected) = revision.witness.as_deref().and_then(witness::content_fact)
            && witness::content_of_path(&path, revision.length)? != expected
        {
            return Err(fsio::invalid("working revision content changed"));
        }
    }
    let destination = manifest.destination.as_deref().map(Path::new);
    if let Some(path) = destination {
        external(path)?;
    }
    for record in manifest
        .pending_publish
        .iter()
        .chain(manifest.unsettled.iter().flatten())
    {
        publication_files(record)?;
    }
    if let Some(name) = manifest.drafts.as_deref() {
        let bytes = read(&dir.join(name))?;
        let drafts = crate::bounded_json::from_slice(&bytes)?;
        let current = manifest.current.as_ref();
        if current.is_none() {
            let path = destination.ok_or_else(|| fsio::invalid("draft has no source"))?;
            let baseline = manifest.baseline.as_deref();
            let fact =
                witness::file_witness(path, baseline.and_then(witness::content_fact).is_some())?;
            if !witness::same(fact.as_deref(), baseline) {
                return Err(fsio::invalid("draft source has changed"));
            }
        }
        let view = current.map(|revision| dir.join(&revision.file));
        let view = view
            .as_deref()
            .or(destination)
            .ok_or_else(|| fsio::invalid("draft has no working copy"))?;
        recovery::decode(&drafts, dir, &manifest, "unclaimed", recovery::pages(view))
            .map_err(fsio::invalid)?;
    }
    Ok(())
}

pub(super) fn inspect(root: &Path) -> io::Result<Checked> {
    let documents = root.join(DOCUMENTS_DIR);
    fsio::assert_no_symlink(&documents)?;
    let mut ids = BTreeSet::new();
    let mut refused = BTreeSet::new();
    for id in fsio::list(&documents)? {
        // Work lives in directories only. A file here came from outside the app (`.DS_Store`).
        if documents.join(&id).symlink_metadata()?.is_file() {
            stderr_line!("evb-viewer-next: recovery skips a file that is not a document: {id:?}");
            continue;
        }
        if !manifest::is_store_id(&id) {
            return Err(fsio::invalid("unrecognized document directory"));
        }
        let dir = documents.join(&id);
        if let Err(error) = document(&dir) {
            stderr_line!("evb-viewer-next: recovery leaves document {id} as it is: {error}");
            refused.insert(id.clone());
        }
        if dir.join(MANIFEST_NAME).try_exists()? {
            ids.insert(id);
        }
    }
    let originals = root.join(signed::DIR);
    for name in files(&originals)? {
        if interrupted_write(&name).is_some() {
            continue;
        }
        let protected = name
            .strip_suffix(".json")
            .filter(|id| manifest::is_store_id(id))
            .and_then(|id| signed::read(root, id))
            .ok_or_else(|| fsio::invalid("unrecognized signed original record"))?;
        if !PathBuf::from(protected.raw_path).is_absolute() {
            return Err(fsio::invalid("invalid signed original path"));
        }
    }
    let workspaces = root.join(WORKSPACES_DIR);
    let mut checked = Checked {
        documents: ids.len(),
        checkpoints: 0,
        write_budget: 2 * 4096,
        refused,
    };
    for name in files(&workspaces)? {
        if interrupted_write(&name).is_some() {
            continue;
        }
        if !name
            .strip_suffix(".json")
            .is_some_and(manifest::is_store_id)
        {
            return Err(fsio::invalid("unrecognized workspace record"));
        }
        let bytes = read(&workspaces.join(name))?;
        let stored = Stored::decode(&bytes)
            .map_err(fsio::invalid)?
            .ok_or_else(|| fsio::invalid("unrecognized workspace layout"))?;
        for id in stored.directories.values().filter(|id| !ids.contains(*id)) {
            // The old app removes a discarded document before it rewrites the window record. A
            // directory that is still there may hold work, so only one that is gone is skipped.
            if let Err(error) = documents.join(id).symlink_metadata()
                && fsio::is_missing(&error)
            {
                stderr_line!("evb-viewer-next: a window names document {id}, which is gone");
                continue;
            }
            return Err(fsio::invalid(
                "workspace references a document directory that cannot be read",
            ));
        }
        checked.checkpoints += 1;
        checked.write_budget = checked
            .write_budget
            .saturating_add(bytes.len() as u64 + 4096);
    }
    Ok(checked)
}
