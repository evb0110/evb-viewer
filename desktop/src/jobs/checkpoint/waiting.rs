use super::{CheckpointStore, DirCheckpoints, Identity, RECORD_FILE, Slot};
use crate::{
    jobs::{Output, Workspace},
    store::{fsio, witness},
};
use serde_json::Value;
use std::{fs, io, path::Path, sync::Arc};

const RESERVE: &str = ".evb-receipt-reserve";
const WAITING: &str = ".evb-waiting.json";

impl Slot {
    pub(crate) fn waiting(dir: &Path) -> bool {
        !matches!(fs::symlink_metadata(dir.join(WAITING)),Err(e) if e.kind()==io::ErrorKind::NotFound)
    }

    pub(crate) fn for_result(profile: &Path, mut id: Identity, attempt: u64) -> io::Result<Self> {
        let store = DirCheckpoints::new(&profile.join("finished-v1"));
        let slot = match store.claim(&id, attempt)? {
            Some(slot) => slot,
            None => {
                id.key = fsio::random_hex(32);
                store
                    .claim(&id, attempt)?
                    .ok_or_else(|| io::Error::other("result slot busy"))?
            }
        };
        fs::write(slot.dir.join(RESERVE), vec![0u8; 65536])?;
        for dir in slot.dir.ancestors().take(4) {
            fsio::sync_dir(dir)?;
        }
        Ok(slot)
    }
}

impl Output {
    /// Only after the operation has validated its report and file. The old
    /// checkpoint remains intact throughout finalization, including on ENOSPC.
    pub fn validated(&self, action: Value) -> io::Result<()> {
        let Some(Workspace::Checkpoint(_, slot)) = &self.holder else {
            return Err(io::Error::other("no checkpoint"));
        };
        let file = fs::File::options().write(true).open(&self.path)?;
        fsio::sync_file(&file)?;
        let len = file.metadata()?.len();
        let receipt = serde_json::json!({
            "id":fsio::random_uuid(), "action":action,
            "file":self.path.strip_prefix(&slot.dir).map_err(io::Error::other)?,
            "content":witness::content_of_path(&self.path,len)?
        });
        for dir in self.path.ancestors().skip(1).take_while(|d| *d != slot.dir) {
            fsio::sync_dir(dir)?;
        }
        fs::remove_file(slot.dir.join(RESERVE))?;
        fsio::write_private(&slot.dir.join(WAITING), &serde_json::to_vec(&receipt)?)
    }

    /// Release the claim without settling an uncommitted result. Even if
    /// writing the receipt failed, its resumable checkpoint still exists.
    pub fn defer(mut self) {
        drop(self.holder.take());
    }

    /// A committed adoption or explicit discard is the only authority to
    /// retire a waiting result. Drop alone only releases its lock.
    pub fn retire(&self) -> io::Result<()> {
        let Some(Workspace::Checkpoint(_, slot)) = &self.holder else {
            return Ok(());
        };
        for name in [RECORD_FILE, WAITING] {
            fsio::remove_on_drive(&slot.dir.join(name))?;
            fsio::sync_dir(&slot.dir)?;
        }
        Ok(())
    }

    /// Run on a worker. Never follow receipt paths outside this claim.
    pub fn recover(profile: &Path) -> Vec<(Self, Value)> {
        let store = Arc::new(DirCheckpoints::new(&profile.join("finished-v1")));
        store.sweep(super::MAX_AGE);
        let Ok(entries) = fs::read_dir(&store.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let dir = entry.path();
                entry.file_type().ok()?.is_dir().then_some(())?;
                let owner = DirCheckpoints::lock(&dir, true).ok()??;
                let receipt: Value =
                    serde_json::from_slice(&fs::read(dir.join(WAITING)).ok()?).ok()?;
                let relative = Path::new(receipt["file"].as_str()?);
                let path = crate::jobs::scratch::result_path(&dir, relative)?;
                if !witness::holds(&path, receipt["content"].as_str()?).ok()? {
                    return None;
                }
                let slot = Slot {
                    dir,
                    resumed: false,
                    owner: Some(owner),
                };
                let holder = Some(Workspace::Checkpoint(store.clone(), slot));
                Some((Self { path, holder }, receipt))
            })
            .collect()
    }
}
