use super::*;
use crate::{
    jobs::{Output, Workspace},
    store::{Store, fsio, manifest, meanwhile},
};
use std::sync::Arc;

const PREPARED: &str = ".evb-prepared";
pub(crate) const WAITING: &str = ".evb-waiting.json";
pub type Entry = (PathBuf, io::Result<Value>);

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
fn payload(dir: &Path) -> io::Result<PathBuf> {
    for child in fs::read_dir(dir)? {
        let entry = child?;
        let file = entry.path().join("output");
        if entry.file_type()?.is_dir() && file.try_exists()? && file.symlink_metadata()?.is_file() {
            return Ok(PathBuf::from(entry.file_name()).join("output"));
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

impl Slot {
    pub(crate) fn waiting(dir: &Path) -> bool {
        dir.join(WAITING).try_exists().unwrap_or(true)
            || (dir.join(PREPARED).try_exists().unwrap_or(true)
                && !matches!(payload(dir),Err(e) if e.kind()==io::ErrorKind::NotFound))
    }

    pub(in crate::jobs) fn finish(&self, path: &Path) {
        let prepared = self.dir.join(PREPARED);
        if !prepared.try_exists().unwrap_or(true) {
            self.prune(path);
            return;
        }
        let finish = || {
            fs::rename(prepared, self.dir.join(WAITING))?;
            fsio::sync_dir(&self.dir)?;
            fsio::sync_file(&fs::File::options().write(true).open(path)?)?;
            fsio::sync_dir(path.parent().unwrap())
        };
        match finish() {
            Ok(()) => self.prune(path),
            Err(e) => crate::app_log::error(&format!("scan handoff: {e}")),
        }
    }
}

fn read(dir: &Path) -> io::Result<Value> {
    let waiting = dir.join(WAITING);
    let file = if waiting.try_exists()? {
        waiting
    } else {
        dir.join(PREPARED)
    };
    let mut receipt: Value = serde_json::from_slice(&fs::read(file)?)?;
    let id = receipt["id"].as_str().unwrap_or_default();
    if !id.starts_with("finished-") || !manifest::is_store_id(id) {
        return Err(fsio::invalid("bad result id"));
    }
    receipt["file"] = payload(dir)?.to_string_lossy().as_ref().into();
    Ok(receipt)
}

impl Output {
    pub fn validated(&self, summary: Value) -> io::Result<()> {
        let slot = match &self.holder {
            Some(Workspace::Checkpoint(_, slot)) if Slot::waiting(&slot.dir) => slot,
            _ => return Ok(()),
        };
        let mut receipt = read(&slot.dir)?;
        receipt["summary"] = summary;
        receipt["content"] =
            witness::content_of_path(&self.path, self.path.metadata()?.len())?.into();
        fsio::write_private(&slot.dir.join(WAITING), &serde_json::to_vec(&receipt)?)
    }

    pub fn retire(&self) -> io::Result<()> {
        if let Some(Workspace::Checkpoint(_, slot)) = &self.holder {
            retire(&slot.dir)?;
        }
        Ok(())
    }

    pub fn recover(profile: &Path, store: &Store) -> Vec<Entry> {
        let slots = DirCheckpoints::new(&profile.join(RESULTS));
        slots.sweep(super::MAX_AGE);
        let Ok(entries) = fs::read_dir(&slots.root) else {
            return vec![];
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let dir = entry.path();
                if !entry.file_type().is_ok_and(|t| t.is_dir()) || !Slot::waiting(&dir) {
                    return None;
                }
                let receipt = read(&dir).and_then(|r| {
                    let id = r["id"].as_str().unwrap();
                    let docs = store.root().join(manifest::DOCUMENTS_DIR);
                    let doc = docs.join(id);
                    if !store.root().join(format!(".{id}")).try_exists()? {
                        if !doc.try_exists()? {
                            return Ok(Some(r));
                        }
                        let m = meanwhile::read_manifest(&doc)?;
                        if match m.current.as_ref() {
                            Some(rev) => doc.join(&rev.file).metadata()?.len() != rev.length,
                            None => m.destination.is_none() && !m.is_discarded(),
                        } {
                            return Err(fsio::invalid("incomplete result"));
                        }
                        fsio::sync_dir(&docs)?;
                    }
                    if let Some(_owner) = DirCheckpoints::lock(&dir, true)?
                        && read(&dir)?["id"] == id
                    {
                        retire(&dir)?;
                    }
                    Ok(None)
                });
                receipt.transpose().map(|result| (dir, result))
            })
            .collect()
    }
}

fn retire(dir: &Path) -> io::Result<()> {
    for file in [RECORD_FILE, PREPARED, WAITING] {
        fsio::remove_on_drive(&dir.join(file))?;
        fsio::sync_dir(dir)?;
    }
    Ok(())
}
