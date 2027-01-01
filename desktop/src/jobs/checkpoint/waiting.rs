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
    Pdf { file: &'a Path, id: String },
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
        slot.arm(action)?;
        Ok(Self::Checkpoint(store, slot))
    }

    /// Same checkpoint key as the requested job, with no recovery intent.
    pub(in crate::jobs) fn browse(profile: &Path, id: Identity, attempt: u64) -> io::Result<Self> {
        let store = Arc::new(DirCheckpoints::new(&profile.join(RESULTS)));
        let slot = store
            .claim(&id, attempt)?
            .ok_or_else(|| io::Error::other("result slot busy"))?;
        // A previous interrupted explicit request may still own this slot.
        if slot.dir.join(PREPARED).try_exists()? {
            return Err(io::Error::other("interrupted result"));
        }
        Ok(Self::Checkpoint(store, slot))
    }
}

impl Slot {
    fn arm(&self, action: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(action)?;
        bytes.resize(bytes.len().max(65536), b' ');
        fsio::write_private(&self.dir.join(PREPARED), &bytes)?;
        for dir in self.dir.ancestors().skip(1).take(3) {
            fsio::sync_dir(dir)?;
        }
        Ok(())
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
                // Combine writes straight to output. Only a successful engine exit
                // promotes its receipt. A cut conversion can still contain pages.
                && !identity(dir).is_ok_and(|r| r["kind"] == "combine")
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
        #[cfg(test)]
        crate::store::drill::point("scan-read-prepared")?;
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
    pub(crate) fn request_scan(&self, action: &Value) -> io::Result<()> {
        if let Some(Workspace::Checkpoint(_, slot)) = &self.holder {
            slot.arm(action)?;
            slot.finish(&self.path);
        }
        Ok(())
    }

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

    // A failed conversion or adoption announces its result immediately. Release
    // the claim here on the worker, before the asynchronous scratch cleanup.
    pub(crate) fn release_waiting(&mut self) {
        if self.result_dir().is_some() {
            drop(self.holder.take());
        }
    }

    pub fn recover(profile: &Path, store: &Store) -> Vec<Entry> {
        let entries = Self::list(profile, store, None);
        DirCheckpoints::new(&profile.join(RESULTS)).sweep(super::MAX_AGE);
        entries
    }
    pub fn list(
        profile: &Path,
        store: &Store,
        startup: Option<&mut std::collections::BTreeSet<String>>,
    ) -> Vec<Entry> {
        let on_startup = startup.is_some();
        let mut ignored = Default::default();
        let adoptions = startup.unwrap_or(&mut ignored);
        let slots = DirCheckpoints::new(&profile.join(RESULTS));
        let entries = match fs::read_dir(&slots.root) {
            Ok(entries) => entries,
            // Windows also reports NotFound when finished-v1 is a file.
            Err(e) if e.kind() == io::ErrorKind::NotFound && !profile.join(RESULTS).is_file() => {
                return vec![];
            }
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
                // Only at startup. A later refresh may fall between the two
                // attempts as Clean up takes over an in-flight conversion.
                if on_startup
                    && (entry.join(RECORD_FILE).is_file() || entry.join(RETIRED).is_file())
                    && let Ok(Some(slot)) = lock(&entry)
                    && absent(WAITING)
                    && absent(PREPARED)
                {
                    slots.settle(slot, false);
                }
                continue;
            }
            // A conversion owns its result through validation and adoption.
            // A refresh for another scan must never advertise this one yet.
            let owner = lock(&entry);
            if matches!(owner, Ok(None)) {
                // The owner can rename PREPARED to WAITING during this read.
                // Reserve what we can, but only the owner can report a failure.
                if let Ok(receipt) = identity(&entry) {
                    adoptions.insert(receipt["id"].as_str().unwrap().to_owned());
                }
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

                let _owner = owner?;
                let marker = store.root().join(format!(".{id}"));
                if marker.try_exists()? {
                    if fs::read(&marker)? != b"consumed" {
                        return Err(fsio::invalid("invalid result acknowledgement"));
                    }
                    retire(&entry)?;
                    adoptions.remove(id);
                    fsio::remove_on_drive(&marker)?;
                    return Ok(None);
                }
                if exists? {
                    if matches!(receipt["kind"].as_str(), Some("scan-convert" | "combine"))
                        && unfinished(&doc)?
                    {
                        receipt["verify"] = true.into();
                        return with_file(&entry, receipt).map(Some);
                    }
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

fn unfinished(doc: &Path) -> io::Result<bool> {
    Ok(doc.symlink_metadata()?.is_dir() && !manifest::is_in(doc)?)
}

fn lock(dir: &Path) -> io::Result<Option<Slot>> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(fsio::invalid("invalid result directory"));
    }
    Ok(DirCheckpoints::lock(dir, true)?.map(|owner| Slot {
        dir: dir.to_owned(),
        owner: Some(owner),
        resumed: false,
    }))
}

fn claim(dir: &Path, expected: &Value) -> io::Result<Slot> {
    let changed = || fsio::invalid("finished result changed or busy");
    let slot = lock(dir)?.ok_or_else(changed)?;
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

pub(crate) fn retire(dir: &Path) -> io::Result<()> {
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
    let mut id = r["id"].as_str().unwrap().to_owned();
    let doc = store.root().join(manifest::DOCUMENTS_DIR).join(&id);
    let changed = || fsio::invalid("scan result changed or damaged");
    let interrupted = existing && r["file"].is_string();
    if store.root().join(format!(".{id}")).try_exists()?
        || doc.try_exists()? != existing
        || (interrupted && !unfinished(&doc)?)
        || (!interrupted && store.leaves_alone(&id))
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
    let made = if existing && !interrupted {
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
        let made = adopt(Selected::AlreadyAdopted(id.clone()))?;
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
        let hash = check(&file)?;
        if interrupted {
            // Startup protects the old folder for this entire session. Leave it
            // untouched. Commit the new identity BEFORE creating any new bytes
            // so a second crash also has just one document to reconcile.
            id = format!("finished-{}", fsio::random_uuid());
            r["id"] = id.clone().into();
            r["content"] = hash.into();
            fsio::write_private(&dir.join(WAITING), &serde_json::to_vec(&r)?)?;
        }
        let made = adopt(Selected::Pdf {
            file: &file,
            id: id.clone(),
        })?;
        if interrupted {
            let copy = store.root().join(manifest::DOCUMENTS_DIR).join(&id);
            let first = crate::store::meanwhile::read_manifest(&copy)?
                .current
                .ok_or_else(changed)?;
            if !witness::holds(&copy.join(first.file), r["content"].as_str().unwrap())? {
                return Err(changed());
            }
        }
        Some(made)
    };
    if made.is_some() {
        consume(dir, store, &id)?;
    }
    if !Slot::waiting(dir) {
        let _ = DirCheckpoints::discard(dir, slot.owner.take().unwrap());
    }
    Ok(made)
}

#[cfg(test)]
mod tests;
