use super::*;
use crate::{
    jobs::{Output, Workspace},
    store::{Store, fsio, manifest},
};
use std::sync::Arc;

const PREPARED: &str = ".evb-prepared";
pub(crate) const WAITING: &str = ".evb-waiting.json";
pub type Entry = (PathBuf, io::Result<Value>);

pub enum Selected<'a> {
    AlreadyAdopted(String),
    Pdf(&'a Path),
}

const RESULTS: &str = "finished-v1";

impl Workspace {
    pub(in crate::jobs) fn prepare(
        profile: &Path,
        mut id: Identity,
        attempt: u64,
        action: &Value,
    ) -> io::Result<Self> {
        let store = Arc::new(DirCheckpoints::new(&profile.join(RESULTS)));
        let slot = match store.claim(&id, attempt)? {
            Some(slot) => slot,
            None => {
                id.key = fsio::random_hex(32);
                store
                    .claim(&id, attempt)?
                    .ok_or_else(|| io::Error::other("result slot busy"))?
            }
        };
        let mut bytes = serde_json::to_vec(action)?;
        bytes.resize(bytes.len().max(65536), b' ');
        fsio::write_private(&slot.dir.join(PREPARED), &bytes)?;
        for dir in slot.dir.ancestors().skip(1).take(3) {
            fsio::sync_dir(dir)?;
        }
        Ok(Self::Checkpoint(store, slot))
    }
}

// Scan conversion publishes only a checked PDF as <engine key>/output.
// Even a failed receipt rename must protect that file from the next claim.
fn find_payload(dir: &Path) -> io::Result<Option<PathBuf>> {
    for child in fs::read_dir(dir)? {
        let entry = child?;
        let path = PathBuf::from(entry.file_name()).join("output");
        if entry.file_type()?.is_dir() {
            match dir.join(&path).symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
                Ok(m) if m.is_file() => return Ok(Some(path)),
                _ => return Err(fsio::invalid("invalid waiting PDF")),
            }
        }
    }
    Ok(None)
}

impl Slot {
    pub(crate) fn waiting(dir: &Path) -> bool {
        dir.join(WAITING).try_exists().unwrap_or(true)
            || (dir.join(PREPARED).try_exists().unwrap_or(true)
                && !matches!(find_payload(dir), Ok(None)))
    }

    pub(in crate::jobs) fn finish(&self, path: &Path) {
        let prepared = self.dir.join(PREPARED);
        if !prepared.try_exists().unwrap_or(true) {
            self.prune(path);
            return;
        }
        let finish = || {
            fsio::sync_file(&fs::File::options().write(true).open(path)?)?;
            fsio::sync_dir(path.parent().unwrap())?;
            fs::rename(prepared, self.dir.join(WAITING))?;
            fsio::sync_dir(&self.dir)
        };
        match finish() {
            Ok(()) => self.prune(path),
            Err(e) => crate::app_log::error(&format!("scan handoff: {e}")),
        }
    }
}

fn identity(dir: &Path) -> io::Result<Value> {
    let mut file = dir.join(WAITING);
    if !file.try_exists()? {
        file.set_file_name(PREPARED);
    }
    let mut receipt: Value = serde_json::from_slice(&fs::read(file)?)?;
    let id = receipt["id"].as_str().unwrap_or_default();
    if !id.starts_with("finished-") || !manifest::is_store_id(id) {
        return Err(fsio::invalid("bad result id"));
    }
    receipt.as_object_mut().unwrap().remove("verify");
    receipt.as_object_mut().unwrap().remove("file");
    Ok(receipt)
}

fn with_file(dir: &Path, mut receipt: Value) -> io::Result<Value> {
    let file = find_payload(dir)?.ok_or(io::ErrorKind::NotFound)?;
    receipt["file"] = file.to_string_lossy().as_ref().into();
    Ok(receipt)
}

impl Output {
    pub fn validated(&self, summary: Value) -> io::Result<()> {
        let Some(dir) = self.result_dir() else {
            return Ok(());
        };
        let mut receipt = with_file(dir, identity(dir)?)?;
        receipt["summary"] = summary;
        receipt["content"] =
            witness::content_of_path(&self.path, self.path.metadata()?.len())?.into();
        fsio::write_private(&dir.join(WAITING), &serde_json::to_vec(&receipt)?)
    }

    pub fn result_dir(&self) -> Option<&Path> {
        match &self.holder {
            Some(Workspace::Checkpoint(_, slot)) if Slot::waiting(&slot.dir) => Some(&slot.dir),
            _ => None,
        }
    }

    pub fn recover(profile: &Path, store: &Store) -> Vec<Entry> {
        let entries = Self::list(profile, store, &mut Default::default());
        DirCheckpoints::new(&profile.join(RESULTS)).sweep(super::MAX_AGE);
        entries
    }
    pub fn list(
        profile: &Path,
        store: &Store,
        adoptions: &mut std::collections::BTreeSet<String>,
    ) -> Vec<Entry> {
        let slots = DirCheckpoints::new(&profile.join(RESULTS));
        let entries = match fs::read_dir(&slots.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return vec![],
            Err(e) => return vec![(slots.root, Err(e))],
        };
        let mut results = vec![];
        for entry in entries {
            let entry = match entry.and_then(|e| Ok((e.file_type()?, e.path()))) {
                Ok((kind, dir)) if kind.is_dir() => dir,
                Ok(_) => continue,
                Err(e) => {
                    results.push((slots.root.clone(), Err(e)));
                    continue;
                }
            };
            let absent = |name: &str| matches!(entry.join(name).try_exists(), Ok(false));
            if absent(WAITING) && absent(PREPARED) {
                continue;
            }
            let result = identity(&entry).and_then(|mut receipt| {
                let id = receipt["id"].as_str().unwrap();
                let doc = store.root().join(manifest::DOCUMENTS_DIR).join(id);
                let exists = doc.try_exists();
                // Reserve even if the store or the payload has gone offline.
                if !matches!(exists, Ok(false)) {
                    adoptions.insert(id.to_owned());
                }

                let marker = store.root().join(format!(".{id}"));
                if marker.try_exists()? {
                    let _owner = claim(&entry, &receipt)?;
                    if fs::read(&marker)? != b"consumed" {
                        return Err(fsio::invalid("invalid result acknowledgement"));
                    }
                    retire(&entry)?;
                    adoptions.remove(id);
                    fsio::remove_on_drive(&marker)?;
                    return Ok(None);
                }
                if exists? {
                    if store.leaves_alone(id) {
                        return Err(fsio::invalid("adoption refused"));
                    }
                    crate::store::meanwhile::read_manifest(&doc)?;
                    receipt["verify"] = true.into();
                    return Ok(Some(receipt));
                }
                Slot::waiting(&entry)
                    .then(|| with_file(&entry, receipt))
                    .transpose()
            });
            if let Some(r) = result.transpose() {
                results.push((entry, r));
            }
        }
        results
    }
}

fn claim(dir: &Path, expected: &Value) -> io::Result<Slot> {
    let changed = || fsio::invalid("finished result changed or busy");
    if !dir.symlink_metadata()?.is_dir() {
        return Err(changed());
    }
    let slot = Slot {
        dir: dir.to_owned(),
        owner: Some(DirCheckpoints::lock(dir, true)?.ok_or_else(changed)?),
        resumed: false,
    };
    let mut found = identity(dir)?;
    if expected["file"].is_string() {
        found = with_file(dir, found)?;
    }
    if found != *expected {
        return Err(changed());
    }
    Ok(slot)
}

// Called with the result claim, only after the document and its parent are durable.
// Do not expose the document for close until one of these writes succeeds.
pub fn consume(dir: &Path, store: &Store, id: &str) -> io::Result<()> {
    retire(dir).or_else(|_| {
        if !Slot::waiting(dir) {
            return fsio::sync_dir(dir);
        }
        fsio::write_private(&store.root().join(format!(".{id}")), b"consumed")
    })
}

fn retire(dir: &Path) -> io::Result<()> {
    for file in [RECORD_FILE, PREPARED, WAITING] {
        fsio::remove_on_drive(&dir.join(file))?;
        fsio::sync_dir(dir)?;
    }
    Ok(())
}

/// Only the worker holding this receipt may check, adopt or discard it.
pub fn act<T>(
    store: &Store,
    dir: &Path,
    mut r: Value,
    discard: bool,
    adopt: impl FnOnce(Selected) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let existing = r.as_object_mut().unwrap().remove("verify").is_some();
    let mut slot = claim(dir, &r)?;
    let id = r["id"].as_str().unwrap();
    let doc = store.root().join(manifest::DOCUMENTS_DIR).join(id);
    let changed = || fsio::invalid("scan result changed or damaged");
    if store.leaves_alone(id)
        || store.root().join(format!(".{id}")).try_exists()?
        || doc.try_exists()? != existing
    {
        return Err(changed());
    }
    let check = |file: &Path| {
        let hash = witness::content_of_path(file, file.metadata()?.len())?;
        if r.get("content").is_some_and(|v| v != &hash) {
            return Err(changed());
        }
        Ok(hash)
    };
    let made = if existing {
        let m = crate::store::meanwhile::read_manifest(&doc)?;
        if m.current.is_none() && m.baseline.is_none() {
            return Err(changed());
        }
        let original = m
            .current
            .filter(|rev| rev.id == 1 && m.next == 2 && m.destination.is_none());
        if let Some(rev) = &original
            && let Some(hash) = r["content"].as_str()
            && !witness::holds(&doc.join(&rev.file), hash)?
        {
            return Err(changed());
        }
        fsio::sync_dir(doc.parent().unwrap())?;
        let made = adopt(Selected::AlreadyAdopted(id.to_owned()))?;
        let verified = match find_payload(dir) {
            Ok(None) => true,
            Ok(Some(path)) => check(&dir.join(path)).is_ok_and(|hash| {
                r.get("content").is_some()
                    || original.as_ref().is_some_and(|rev| {
                        witness::holds(&doc.join(&rev.file), &hash).unwrap_or(false)
                    })
            }),
            Err(_) => false,
        };
        if !verified {
            return Ok(Some(made));
        }
        Some(made)
    } else if discard {
        retire(dir)?;
        None
    } else {
        let file = dir.join(r["file"].as_str().unwrap());
        check(&file)?;
        Some(adopt(Selected::Pdf(&file))?)
    };
    if made.is_some() {
        consume(dir, store, id)?;
    }
    if !Slot::waiting(dir) {
        let _ = DirCheckpoints::discard(dir, slot.owner.take().unwrap());
    }
    Ok(made)
}

#[cfg(all(test, unix))]
mod tests;
